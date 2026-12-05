<!-- cspell:ignore SvqdetaN Svqdeta xQwErTy speUIDYP aeiouy ahbr Sybil pseudonymity pseudonymously unlinkable triager triagers reidentify allowlisted HMAC hmac previewable refusable hosters SQLSTATE -->

# Breakage Ingestion API

> **Status:** ⚠ Partial: per component in
> [Implementation Status](#implementation-status). Milestones BI1-BI7 (with
> BI1b, BI2b, BI5b) and BI8 in
> [2026-10-23-Breakage-Ingestion-API.milestones.org](../milestones/2026-10-23-Breakage-Ingestion-API.milestones.org).
> Goals are `[status:proposed]` until the developer confirms them. The code
> this spec builds on was read on `agents` @ `e500fafa8` (`agent-harbor`) and
> `agents` @ `d048c1d` (`platform`) on 2026-10-23.

## Overview

Several Agent Harbor (AH) subsystems parse the APIs and web pages of
third-party providers, and providers change them without notice. The first
such subsystem is the account limits dashboard
([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md)). Its collectors
read provider usage APIs (`provider_api`), browser pages (`browser_page`),
agent output (`agent_output`) and, passively, the limit headers and usage
bodies that pass through the LLM proxy (`proxy_header`, `proxy_body`). When a
provider changes a shape, the parser fails with `CollectError::Drift { surface }`
and the collector records `last_outcome = drift`.

Today a drift is visible only on the device where it happened ("Collector
needs update (drift)" on the dashboard card), and a maintainer learns about it
only when an operator notices and files an issue by hand (the AL milestones'
manual step "Record any parser drift as an issue with the response shape
(values replaced), never the response itself"). A provider change that breaks
every installation at once is therefore discovered late, one operator at a
time.

This spec defines the **Breakage Ingestion API**, a platform service through
which AH installations that have opted in send **breakage reports**: small,
closed-schema records that say which integration broke and how, and never
carry a payload, a secret or a personal identifier. The service validates every
report against an allow-list, refuses anything outside it, groups the accepted
reports into **breakage groups**, and gives the maintainers a triage surface.

The service is general infrastructure. Any AH subsystem that parses an
external surface can report through it. The account limits dashboard is the
first `subsystem`.

It has four parts:

- a **report contract** with one shared validator, a client-side report
  builder and the client runtime (consent gate, aggregation, sender) in a new
  `agent-harbor` crate, `ah-breakage-report`;
- an **ingest service** in a new `platform` crate, `ah-breakage-ingest`, with
  its own Postgres database;
- a **triage surface** for maintainers: operator REST routes, a triage CLI
  and an admin WebUI page;
- the **`ah breakage-reports` CLI** and the daemon's outbox, through which an
  operator opts in, previews and audits what is sent.

### Related specifications

- [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md): the first
  subsystem. Its collectors, sources, surfaces and `Drift` outcome are the
  vocabulary this spec reuses.
- [Sensitive-Data-Sources.md](Sensitive-Data-Sources.md): masking and
  "display is disclosure"
  ([SDS-AREQ7](Sensitive-Data-Sources.md#sds-areq7-credentials-are-masked-in-responses-on-every-surface),
  [SDS-AREQ12](Sensitive-Data-Sources.md#sds-areq12-whatever-the-ui-displays-is-assumed-to-be-extracted)).
- [Configuration.md](Configuration.md): layered configuration, admin-enforced
  values and the monotonic policy floor for security-critical keys.
- [OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md):
  the draft `[telemetry]` section. This spec deliberately does not share it
  (see [Configuration keys](#configuration-keys)).
- [Platform-API.md](../platform/specs/Platform-API.md): platform API
  conventions (OpenAPI 3.1 from Rust types, RFC 9457 Problem+JSON,
  `{ items, next_cursor }` lists, `Idempotency-Key`, named permissions).
- [Operator-Console-PRD.md](../platform/specs/Operator-Console-PRD.md): the
  operator plane (`/operator/v1/*`, operator roles, JIT elevation, audit).
- [Platform-Threat-Model.md](../platform/specs/Platform-Threat-Model.md):
  tenant isolation and the admin-plane split.

## Implementation Status

| Component                                                              | Status | Notes                                                                                                                    |
| ---------------------------------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------ |
| Report contract: types, registry, validator, detectors                 | ✓      | BI1: `crates/ah-breakage-report` (see [Implementation](#implementation))                                                 |
| Field path builder, fingerprint and aggregation (`ah-breakage-report`) | ✓      | BI1b: `crates/ah-breakage-report` (see [Implementation](#implementation))                                                |
| Ingest service: registration, ingest, storage, grouping                | ✓      | BI2: `platform/crates/ah-breakage-ingest` (see [Implementation](#implementation))                                        |
| Ingest rate limits (`ah-auth` keyed limiter)                           | ✓      | BI2b: `platform/crates/ah-breakage-ingest/src/limits.rs`, `ah-auth` (platform agents @ 1b69ced)                          |
| Operator triage REST and the triage CLI                                | ✓      | BI3: `platform/crates/ah-breakage-ingest/src/triage/`, `src/triage_cli.rs` (platform agents @ 809e4d7)                   |
| Retention jobs, regression reopening and service metrics               | ✓      | BI4: `src/retention.rs`, `src/regression.rs`, `src/metrics.rs` (platform agents @ bcb2def)                               |
| Client runtime: configuration, consent gate, outbox, sender, local log | ✓      | BI5: `crates/ah-breakage-report/src/client/`, `ah-config-types/src/breakage_reports.rs`                                  |
| Daemon outbox route and `ah breakage-reports`                          | ✓      | BI5b: `ah-rest-server/src/handlers/breakage_reports.rs`, `ah-cli/src/breakage_reports_cmd.rs`                            |
| Admin WebUI triage page                                                | ✓      | BI6: `platform/src/admin/BreakageGroup*Page.tsx`, `viewmodel/admin-breakage-vm.ts`, `webui/admin` (platform @ `50a7ef9`) |
| End-to-end check: the client runtime against the real service          | ✓      | BI7: `platform/crates/ah-breakage-ingest/tests/client_e2e_pg.rs` (see [Key Integration Tests](#key-integration-tests))   |
| Deployment module (units, logins, front proxy, retention timer)        | ✓      | BI7: `nix/nixos-modules/ah-breakage-ingest.nix` (see [Deployment](#deployment))                                          |
| Production deployment, live checks, default endpoint                   | ☐      | BI7 NEEDS-LIVE steps; the default endpoint waits on Open Question 1                                                      |
| Early first-event report, raised hour counts, limits of 80 and 400     | ☐      | BI8 in the [milestones](../milestones/2026-10-23-Breakage-Ingestion-API.milestones.org)                                  |
| Account limits wiring (owned by the account limits campaign)           | ☐      | AL22                                                                                                                     |

## Goals `[status:proposed]`

These are the goals as stated by the developer on 2026-10-23, condensed by
the planning agent. They become authoritative requirements once the developer
confirms them.

### BI-AREQ1: Maintainers learn of provider-side breakage fleet-wide and fast

When a provider change breaks an AH integration on the installations that have
opted in, the maintainers see it on one triage surface shortly after the first
installation hits it, with how many installations are affected and which AH
versions they run. Rationale: a provider change usually breaks every
installation at once, and each hour of delay is an hour of wrong data
everywhere. Observed: an installation sends its first report of a breakage
within 5 minutes of the first event (the early report of
[Aggregation](#aggregation)), and a report accepted by the service appears in
the triage list, grouped, within one minute.

### BI-AREQ2: No payload, secret or personal data ever leaves the installation (non-negotiable constraint)

A report carries only non-sensitive shape and diagnostic data. It never
carries a response or request body, a token, a cookie, a credential, an
account name or email, other personal data, raw HTML or DOM, or a usage number.
The service enforces this independently of the client. Rationale: the data
exists to fix parsers, and a single leaked secret would end the operators'
trust in the feature. Observed: tests submit reports carrying each forbidden
class and see every one refused, with nothing of it persisted or logged.
Labelled a non-negotiable constraint because it states the means (a closed
allow-list enforced server-side) the developer requires, not only an outcome.

### BI-AREQ3: Opt-in, previewable, auditable and revocable by the operator

Reporting is off until the operator explicitly consents. The operator can see
exactly what would be sent before sending anything, can read a local log of
everything that was sent, and can turn reporting off at any time, which
deletes their installation's credential on the service. An administrator can
force it off for every user of a host or an organization, and an environment
variable turns it off for a process. Rationale: telemetry the operator did
not choose is not acceptable for a developer tool that handles credentials.
Observed: with no consent nothing is sent; `preview` prints the exact bytes;
`log` lists each sent report; an enforced `false` refuses `enable`.

### BI-AREQ4: Deduplicated, aggregated and bounded

A broken integration produces a bounded number of reports per installation
per hour, however often it fails, and identical breakages from many
installations collapse into one group with counts. Rationale: a parser that
fails on every refresh must not flood the service, and maintainers triage
problems, not events. Observed: a collector failing 1,000 times in an hour
sends at most two reports for that hour (its first event at once, the hour's
count at the hour's end) and is counted once for it; reports from 50
installations of the same breakage form one group with 50 distinct reporters.

### BI-AREQ5: A triage workflow with regression detection

Maintainers can list, filter, sort and inspect groups, change their state
(open, acknowledged, resolved, ignored), link an issue and keep notes. A
resolved group that breaks again on a version that should contain the fix
reopens on its own. Rationale: a fix that did not work must not stay hidden
behind a "resolved" label. Observed: the state machine and the reopen rule are
exercised by tests against the real database.

### BI-AREQ6: Any subsystem can report

The contract, the service and the triage surface are not specific to account
limits. A new subsystem registers its providers, surfaces and variants and
reports through the same path. Rationale: the account limits collectors are
the first of several provider integrations (browser automation, agent
adapters). Observed: the registry and the tests include a second, test-only
subsystem that flows end to end.

### BI-AREQ7: Reporters are pseudonymous and not linkable to a person

The service never learns an account, an email or a stored IP address, and the
maintainers cannot tell which installation sent which report beyond a bounded
period. Rationale: the operator consents to reporting breakage, not to being
tracked. Observed: the schema has no column that holds an IP, an account or an
email; distinct-reporter hashes rotate and their keys are destroyed on
schedule.

### BI-AREQ8: Abuse cannot silence or fabricate a breakage cheaply

An attacker cannot cheaply flood the service, exhaust another installation's
budget, or make a fabricated breakage look widespread. Rationale: maintainers
act on the counts. Observed: rate-limit and suppression tests; distinct
reporter counts separate long-established installations from newly registered
ones.

### BI-AREQ9: Retention is bounded and stated

Every stored record has a stated retention period after which a job deletes
it, and opting out deletes the installation's credential immediately.
Rationale: data that is not kept cannot leak. Observed: retention tests
advance an injected clock and see rows deleted.

### BI-AREQ10: Non-goal: crash reporting, usage analytics and automatic fixes

This service does not collect crashes, stack traces, logs, feature usage or
performance data, and it does not change any parser automatically. Rationale:
each of those has a different privacy profile and deserves its own consent.
Observed: the closed schema has no field that could carry them.

## Terminology

- **Subsystem**: an AH component that parses an external surface and reports
  breakage, for example `account-limits`.
- **Provider**: whoever owns the surface. For `account-limits` this is the
  limit provider (`anthropic`, `openai-chatgpt`, `google-code-assist`, …;
  `LimitProvider` in `crates/ah-account-limits/src/model.rs`).
- **Collection path**: how the subsystem read the surface. For
  `account-limits` it is the observation source (`LimitSource`):
  `proxy_header`, `proxy_body`, `provider_api`, `browser_page`, `agent_output`.
- **Surface**: one parsed endpoint or page, named by a stable id such as
  `anthropic.oauth_usage` (`UsageEndpoint::surface` in
  `crates/ah-account-limits/src/bodies.rs`, the `surface` of
  `CollectError::Drift`).
- **Variant**: one known shape of a surface that the parser accepts. A parser
  that knows several shapes of one surface names the one it selected.
- **Drift**: the account limits word for a response whose shape the parser no
  longer knows. A breakage report generalizes it: drift is the most common
  breakage, and HTTP-level failures that persist are the others.
- **Breakage event**: one failure observed by a subsystem on one device. It
  stays on the device.
- **Breakage report**: what is sent: the aggregate of identical breakage
  events of one installation over one hour.
- **Breakage group**: the service's aggregate of all reports with the same
  group key (see [Grouping](#grouping-and-aggregation)).
- **Installation**: one opted-in AH user profile on one host, identified to
  the service only by a random credential it obtained at opt-in.

## Placement

Serves: BI-AREQ2, BI-AREQ6.

**The contract, the validator, the builder and the client runtime live in a
new `agent-harbor` crate, `crates/ah-breakage-report`.**

- The clients that report (`ah-account-limits`, `llm-api-proxy`, `ah-cli`,
  `ah-rest-server` as the device daemon) are `agent-harbor` crates, and
  `agent-harbor` cannot depend on `platform`: `platform` is a submodule whose
  crates depend on `agent-harbor` crates through
  `path = "../../../crates/…"` (for example
  `platform/crates/ah-platform-analytics/Cargo.toml` on
  `ah-rest-api-contract`). So the contract has to be on the `agent-harbor`
  side, and the server takes it as a path dependency.
- One validator function, `ah_breakage_report::validate_report`, runs on
  both sides: the client calls it before sending (pre-flight), and the server
  calls it as enforcement. The two cannot disagree, because they are the same
  code at the same version.
- A new crate rather than a module of `crates/ah-rest-api-contract`:
  - That crate is the contract of the **local** REST API served by
    `ah-rest-server`. This is a different service with a different operator.
  - It pulls in what the reporters do not need (`ah-config-types`,
    `ethereum_ssz`, `url`), and the first reporter, `ah-account-limits`,
    does not depend on it today.
  - The client runtime (consent gate, outbox, sender) is not a contract and
    does not belong in a contract crate. It sits behind a cargo feature of
    the new crate.
- The crate's default feature set is pure (no I/O, no network). It depends on
  `serde`, `serde_json`, `thiserror`, `regex` and `ah-domain-types` (for the
  shared secret detector, see
  [Disguised data detectors](#disguised-data-detectors)), and, behind a
  `utoipa` feature, `utoipa`; and `sha2` (the workspace's 0.10) for the
  fingerprint.
  `ah-account-limits` already depends on `ah-domain-types`, so taking the
  default features adds no new crate of weight to it, and none of these
  reaches `ah-credentials`, which its dependency-closure test forbids
  (`crates/ah-account-limits/tests/dependency_closure.rs`), or an HTTP
  stack. `tokio` is in the closure, but only through `ah-domain-types` →
  `ah-automation-pacing` (which uses `tokio::time::sleep`), the path
  `ah-account-limits` already has; the crate's own dependency-closure test
  pins that it adds no other path, and a source scan pins that the crate
  names no I/O or network API. The `client` feature adds `reqwest`, `tokio`,
  `uuid` and the outbox. `ah-breakage-ingest` uses `utoipa`.

**The ingest service lives in a new `platform` crate,
`platform/crates/ah-breakage-ingest`.**

- It is a hosted service that the AH maintainers operate for every
  installation. It is not per-operator or per-tenant. `ah-rest-server`'s
  `/api/v1/account-limits` routes are an SDS5 data endpoint scoped to the
  caller's organization (`account_limits_routes` in
  `crates/ah-rest-server/src/server.rs`; `handlers/account_limits.rs`;
  `data_auth.rs`), served by each operator's own daemon or server. Nothing
  there sees more than one operator's data, so fleet-wide grouping cannot
  live there.
- It follows the router style of `platform/crates/ah-platform-api`
  (`src/lib.rs`: one function per router family returning
  `axum::Router<State>`, composed by the caller; `ah-vault-sync` exports a
  router that `ah-platform-api` mounts without a reverse dependency). The
  crate exports `ingest_router(state)` and `triage_router(state)`, usable as a
  library, plus a thin binary that serves them.
- It has **its own Postgres database and migrations**, not tables in the
  tenant platform schema (`platform/crates/ah-platform-api/src/schema/postgres.sql`
  with forced RLS from `rls.sql`):
  - its data is deployment-global, not tenant-scoped, so the tenant RLS
    model (`org_id = ah_security.current_org_id()`) does not apply;
  - the ingest endpoint is reachable by any installation without a platform
    account. Giving its database login no grant on any tenant table bounds
    what a compromise of that endpoint can reach;
  - its retention and scale differ from the tenant data.
    The migrations are versioned and append-only, in the style of
    `platform/crates/ah-billing/migrations/postgres/` with its checksum
    manifest (`crates/ah-billing/tests/fixtures/migration_checksums.sha384`).
    `platform/scripts/hooks/check-migrations-append-only.py` governs the new
    crate's root beside the ah-billing roots, and the crate pins its files in
    its own manifest (`crates/ah-breakage-ingest/tests/fixtures/migration_checksums.sha384`,
    BI2).
- The triage routes belong to the **operator plane**
  ([Operator-Console-PRD.md](../platform/specs/Operator-Console-PRD.md) §1:
  separate origin, operator audience, `/operator/v1/*`). The PRD's
  `/operator/v1` plane is not implemented yet. Its implemented seed is the
  M12 admin plane in `ah-platform-api` (`admin_router`, `admin_plane_router`
  and `admin_handlers::require_operator`: operator-audience bearer token,
  tenant cookie refused, `admin_audit_log`), which is not yet wired into a
  production binary. This spec uses the PRD's prefix and the seed's
  credential (see [Triage surface](#triage-surface)).

**The spec lives in this repository**, beside the account limits spec that is
its first consumer, with one milestones file. The `platform` repository gets a
pointer in `platform/specs/Platform-Architecture-Map.md` and no copy.

## Report contract v1

Serves: BI-AREQ2, BI-AREQ4, BI-AREQ6, BI-AREQ10.

### Example

All values below are invented.

```json
{
  "schema_version": 1,
  "subsystem": "account-limits",
  "provider": "anthropic",
  "collection_path": "provider_api",
  "surface": "anthropic.oauth_usage",
  "variant": "unknown",
  "error_class": "type_mismatch",
  "changed_fields": [
    { "path": "five_hour.utilization", "expected": "number", "observed": "string" },
    { "path": "limits[].resets_at", "expected": "string", "observed": "missing" }
  ],
  "client": {
    "app_version": "0.7.3",
    "component": "daemon",
    "os_family": "linux"
  },
  "window_start": "2026-10-23T14:00:00Z",
  "occurrences": 10
}
```

### Fields

The schema is closed: every object is deserialized with
`#[serde(deny_unknown_fields)]`, every field below is required unless marked
optional, and no field holds free text. A report is UTF-8 JSON of at most
**8 KiB**.

| Field                       | Type             | Constraint                                                                                                                                                                                                                                                                                                           |
| --------------------------- | ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `schema_version`            | integer          | `1`.                                                                                                                                                                                                                                                                                                                 |
| `subsystem`                 | string           | A registered subsystem id (see [Registry](#registry)).                                                                                                                                                                                                                                                               |
| `provider`                  | string           | A provider registered for the subsystem.                                                                                                                                                                                                                                                                             |
| `collection_path`           | string           | A collection path registered for the subsystem. For `account-limits`: `proxy_header`, `proxy_body`, `provider_api`, `browser_page`, `agent_output`.                                                                                                                                                                  |
| `surface`                   | string           | A surface registered for `(subsystem, provider, collection_path)`.                                                                                                                                                                                                                                                   |
| `variant`                   | string           | A variant registered for the surface, or `unknown`.                                                                                                                                                                                                                                                                  |
| `error_class`               | string           | One value of the closed [error class](#error-classes) enum.                                                                                                                                                                                                                                                          |
| `changed_fields`            | array            | 0 to **16** entries, sorted by `path` and without duplicate paths. Required non-empty for the field classes and empty for the others (see [Error classes](#error-classes)).                                                                                                                                          |
| `changed_fields[].path`     | string           | A [field path](#field-paths): at most **160** bytes, at most **8** segments.                                                                                                                                                                                                                                         |
| `changed_fields[].expected` | string           | One of `object`, `array`, `string`, `number`, `bool`, `enum`, `present`.                                                                                                                                                                                                                                             |
| `changed_fields[].observed` | string           | One of `missing`, `null`, `object`, `array`, `string`, `number`, `bool`, `out_of_range`, `unparseable`, `unknown_value`.                                                                                                                                                                                             |
| `client.app_version`        | string           | The AH release version: `^(0\|[1-9][0-9]{0,2})\.(0\|[1-9][0-9]{0,2})\.(0\|[1-9][0-9]{0,2})(-(alpha\|beta\|rc\|dev)(\.[0-9]{1,2})?)?$`, so no component exceeds three digits. No build metadata, no commit hash.                                                                                                      |
| `client.component`          | string           | One of `daemon`, `cli`, `proxy`, `gui`, `server`.                                                                                                                                                                                                                                                                    |
| `client.os_family`          | string           | One of `linux`, `macos`, `windows`, `other`.                                                                                                                                                                                                                                                                         |
| `client.component_version`  | string, optional | The version of the external program whose output was parsed, for `agent_output` only (for example the Claude Code version). Same grammar as `app_version`; the builder omits the field when the program's version does not fit it. Refused on other collection paths.                                                |
| `window_start`              | string           | The start of the aggregation hour, UTC, exactly `YYYY-MM-DDTHH:00:00Z`. The service refuses a value more than 1 hour ahead of its clock or more than 7 days behind it.                                                                                                                                               |
| `occurrences`               | integer          | How many identical breakage events occurred in the hour up to the report, rounded **down to a power of ten**: one of `1`, `10`, `100`, `1000` (1,000 or more sends `1000`). An exact count on the passive paths would measure how much the operator used an agent that hour, so only its order of magnitude is sent. |

There is no field for a request URL, a header value, an HTTP body, an error
message, a stack, a log line, a host name, an account, a device id or a
usage value. A client cannot send one without the report being refused as
`unknown_field`.

The service derives two values from the validated report rather than trusting
the client with them: the **shape fingerprint** and the **group key** (see
[Grouping](#grouping-and-aggregation)). A client-supplied fingerprint would be
128 bits of unverifiable opaque data, which is exactly the kind of channel the
allow-list exists to close.

For the same reason a report carries **no report id**. A client-generated
UUID would be 122 random bits on every report, and the service does not need
one: a report is identified by its natural key, (installation, group key,
`window_start`), which is also what makes a resend idempotent (see
[Responses](#responses)). Without an id the report is also deterministic, so
`ah breakage-reports preview` can print the exact bytes that are later sent.

Every envelope field is there for a stated reason: `schema_version` to
version the body, `window_start` to bound replays and place the report in
an hour, `occurrences` to tell a constant failure from a rare one,
`client.component` and `client.os_family` because collectors differ per
process and per platform, and the versions because regression detection
needs them. A proposal to add a field has to state its reason the same way.

### Error classes

The `error_class` enum is closed and versioned with the schema.

| Class                     | Meaning                                                                                                                             | `changed_fields` |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- | ---------------- |
| `missing_field`           | A member the parser requires is absent.                                                                                             | required         |
| `type_mismatch`           | A member has another JSON type than the parser requires.                                                                            | required         |
| `value_out_of_range`      | A member's value is outside the parser's accepted range (for example a share outside 0-150).                                        | required         |
| `unknown_enum_value`      | A member that the parser reads as an enum has a value it does not know.                                                             | required         |
| `dom_element_missing`     | A browser collector could not find a page element it reads. The path names the collector's own logical field, never a CSS selector. | required         |
| `dom_value_unparseable`   | A page element was found but its content could not be read as the expected type.                                                    | required         |
| `unknown_variant`         | No known variant of the surface matched, and no single member can be blamed.                                                        | empty            |
| `unparseable_body`        | The body is not JSON (or not the expected document type) at all.                                                                    | empty            |
| `body_too_large`          | The body exceeds the parser's bound (for example `MAX_USAGE_BODY_BYTES`).                                                           | empty            |
| `unexpected_redirect`     | A 3xx where the surface used to answer 2xx.                                                                                         | empty            |
| `unexpected_content_type` | A 2xx with a media type the parser does not read.                                                                                   | empty            |
| `http_401`                | Persistent 401 on a credential the subsystem believes valid.                                                                        | empty            |
| `http_403`                | Persistent 403, likewise.                                                                                                           | empty            |
| `http_404`                | The surface answers 404.                                                                                                            | empty            |
| `http_410`                | The surface answers 410.                                                                                                            | empty            |
| `http_429`                | Persistent throttling beyond the provider's announced `Retry-After`.                                                                | empty            |
| `http_5xx`                | Persistent 5xx.                                                                                                                     | empty            |
| `http_other`              | Any other unexpected status.                                                                                                        | empty            |

The HTTP classes exist because a provider change sometimes shows up as a
status rather than a shape: a moved endpoint answers 404, a new required
header answers 401 on every installation at once. One installation's 401 is
usually its own expired credential, so a subsystem reports an HTTP class only
under the persistence rules it states in its handoff (for account limits, see
[Account limits handoff](#account-limits-handoff)), and the triage surface
shows distinct reporters next to occurrences so that a fleet-wide pattern is
distinguishable from one installation's problem.

### Field paths

A field path names a location in the parsed document by its structure only.

- Segments are separated by `.`.
- A segment is a base followed by zero or more `[]` markers. `[]` stands for
  any array element and is written directly after the array's segment
  (`limits[]`, `matrix[][]`), never as an index. The base is one of:
  - an **identifier**: `^[A-Za-z_][A-Za-z0-9_-]{0,63}$` (64 bytes: the
    longest name of the account limits header table,
    `anthropic-ratelimit-unified-overage-surpassed-threshold`, has 55; DS4
    still refuses any single word longer than 24 characters);
  - `*`, which stands for a dynamic map key;
  - nothing, only in the first segment and only before `[]`, for a document
    that is itself an array (`[].name`).
- At most 8 segments and 160 bytes in total. No whitespace, quotes,
  brackets other than `[]`, slashes, `@`, `:`, `?`, `#`, `=`, `%` or
  non-ASCII byte can appear, because none is in the grammar.
- For `browser_page`, the path names the collector's own logical field (for
  example `usage_meter.used`), never a CSS selector, an attribute value or
  page text.
- For `proxy_header`, the path is a header name the parser expects, from the
  parser's own table, lower-cased (for example
  `anthropic-ratelimit-unified-5h-utilization`): a single identifier with no
  capital letter. The validator refuses any other path on this collection
  path as `inconsistent_report`.

**Client-side collapsing.** The builder produces paths from the parser's
knowledge, not by echoing the document:

1. Array indexes always become `[]`.
2. A map key becomes `*` when the parser's schema declares that position
   dynamic (a map keyed by model, bucket or account), and also whenever the
   key fails the identifier grammar or any rule of
   [Disguised data detectors](#disguised-data-detectors). A key that passes
   on its own but makes the whole path trip a detector (a host-like pair, a
   credential word followed by a segment, a secret or 8 digits spread over
   segments) becomes `*` too, and if the path still trips one, the earlier
   named segments become `*` from the nearest backwards; a path of only `*`
   and `[]` trips nothing, so this ends. A push that would exceed 8
   segments or 160 bytes is dropped (a key is first tried as `*`), and the
   path names the deepest ancestor that fits. The builder never emits a
   segment the server would refuse.
3. On every collection path a path names **only a member the parser
   expects**, never an unexpected member it observed. `observed` then says
   what was found at that expected location (`missing`, another type, …).
   Member names a provider adds are chosen by the provider per response:
   the agent's own traffic on the passive paths may carry
   organization-specific members, and a new map on an active path may be
   keyed by an organization or workspace name that passes every detector
   (`acme_platform`). Naming only expected members means every path in a
   report comes from AH's own source code. The maintainer who fixes the
   parser reproduces the new shape with their own account. (A registry of
   the expected paths per surface would let the service enforce this rule
   too; see [Open Questions](#open-questions).)
4. `agent_output` reports name the parser's own pattern id as the single
   path segment (for example `codex_retry_suffix`), never any part of the
   printed line. The validator refuses a path with more than one segment, a
   `[]` or a `*` on this collection path as `inconsistent_report`.

### Registry

Serves: BI-AREQ2, BI-AREQ6.

`ah_breakage_report::registry` is a static, append-only table of subsystems,
their providers and collection paths, the surfaces of each
`(provider, collection_path)` pair, and the variants of each surface:

```rust
pub struct SubsystemSpec {
    pub id: &'static str,                       // "account-limits"
    pub providers: &'static [&'static str],     // "anthropic", "openai-chatgpt", …
    pub collection_paths: &'static [&'static str],
    pub surfaces: &'static [SurfaceSpec],
}

pub struct SurfaceSpec {
    pub id: &'static str,                       // "anthropic.oauth_usage"
    pub provider: &'static str,
    pub collection_paths: &'static [&'static str],
    pub variants: &'static [&'static str],      // "v1", …; "unknown" is implicit
}
```

The server refuses a report naming anything the registry it was built with
does not list (`unregistered_*`). This makes every string in a report other
than the field paths and the versions a member of a closed vocabulary, which
removes those strings as a channel for disguised data entirely.

The cost is ordering: a client that adds a surface emits reports the deployed
service refuses until the service is redeployed with the new registry. The
rule is **server first**: a registry addition lands, the service is deployed,
and only then does a client release emit it. A refused report is logged
locally with its reason (`unregistered_surface`) and dropped; nothing retries
it. The registry is append-only: an id is never renamed or reused, so a group
keeps its meaning. A test in `ah-breakage-report` (`tests/registry.rs`) pins the
production registry against a checked-in snapshot
(`tests/fixtures/registry-v1.snapshot`, one fact per line), so removing or
renaming an id fails the build; an addition passes, and the test log names
the lines to append.

The registry also includes a test-only subsystem, `breakage-selftest`, behind
`cfg(any(test, feature = "test-registry"))`, which the end-to-end tests use to
prove a second subsystem flows (BI-AREQ6). The production service is built
without that feature and refuses it. (`cfg(test)` covers only the crate's own
unit tests; its integration tests, and every other crate, see the subsystem
only with the `test-registry` feature.)

Identifier grammar of every registry id: subsystem and provider
`^[a-z][a-z0-9-]{0,31}$`; collection path `^[a-z][a-z0-9_]{0,31}$`; surface
`^[a-z][a-z0-9_]{0,31}(\.[a-z][a-z0-9_]{0,47}){1,2}$`; variant
`^[a-z][a-z0-9_]{0,23}$`. A registry test checks every entry against these.

### Versioning

- `schema_version` versions the report body; the URL's `/v1` versions the
  HTTP API.
- With `deny_unknown_fields`, any new field or enum value is a breaking change
  for an older service. So every addition, including new enum values and
  registry entries, is deployed **server first**.
- An additive change that an old client never sends (a new optional field, a
  new enum value, a registry entry) keeps `schema_version = 1`.
- A change that alters the meaning of an existing field, removes one, or
  makes an optional field required is `schema_version = 2`. The service then
  accepts versions N and N-1 for at least 180 days, and answers an older
  version with `410` and reason `schema_version_retired`.
- The client sends the highest version its build knows. On `422
schema_version_unsupported` it logs and drops; it never downgrades a report.

## Privacy enforcement

Serves: BI-AREQ2, BI-AREQ7.

### Allow-list validation

`validate_report(bytes) -> Result<ValidatedReport, Rejection>` (with the
system clock) and `validate_report_at(bytes, now_unix)` (with an injected
clock, for the service's tests and its clock abstraction) run these steps in
order and stop at the first failure:

1. Size: at most 8 KiB (the server also enforces this while reading the body,
   before parsing; see [Responses](#responses)).
2. Parse with the closed serde types:
   - bytes that are not one UTF-8 JSON document, trailing bytes, and a
     member name repeated in one object are `malformed_json` (RFC 8259 §4
     leaves duplicates' meaning open, and a parser keeping either value
     would strip the other);
   - an integer `schema_version` other than `1` is
     `schema_version_unsupported`, decided before the members, so a newer
     client's report with members this build does not know gets that reason
     rather than `unknown_field`;
   - an unknown member anywhere is `unknown_field`; a missing one
     `missing_field`; a wrong JSON type, `null` included, `invalid_type`
     (`1.0` is not an integer);
   - `occurrences` outside 1, 10, 100, 1000 is `occurrences_out_of_range`,
     and a value outside a closed enum `invalid_enum_value`. These are
     checked here because the closed types cannot represent other values.
3. Per-field length and grammar checks from the [Fields](#fields) table: a
   string longer than its grammar admits is `field_too_long`; one that does
   not match its grammar (registry ids, versions, `window_start` as a real
   UTC hour) is `invalid_charset`; a field path with a byte outside the path
   alphabet is `invalid_charset` and one made of path bytes that is not a
   path is `invalid_field_path`. Then more than 16 changed fields
   (`too_many_items`) and `changed_fields` sorted by strictly ascending byte
   order of the path (`unsorted_or_duplicate_fields`).
4. Registry membership of `subsystem`, `provider`, `collection_path`,
   `surface` and `variant`, and the consistency of the tuple.
5. Consistency rules (`inconsistent_report` unless noted): `changed_fields`
   required or empty per error class; `component_version` only on
   `agent_output`; single-identifier paths on `proxy_header` (lower case) and
   `agent_output` (see [Field paths](#field-paths)); `window_start` at most 1
   hour ahead of and 7 days behind the clock, both bounds inclusive
   (`timestamp_out_of_range`).
6. The [disguised data detectors](#disguised-data-detectors) on every field
   path segment and every whole path. (The version grammar, at most three
   digits per component, leaves nothing for a detector to find.)

`ValidatedReport` is a distinct type with private fields. The storage layer
accepts only a `ValidatedReport`, so an unvalidated report cannot be stored by
construction.

### Disguised data detectors

The grammar already rules out whitespace, markup, `@`, URLs, query strings
and non-ASCII text. These rules catch data that fits the grammar but is not a
field name. They apply to every path segment (its base, without `[]`; `*`
trips nothing) and, where stated, to the whole path. Since paths name only
expected members (rule 3 of [Field paths](#field-paths)), an honest client
never trips them; they are the service's independent check that it did not.

Two kinds of word are used. **Separator words** split a segment at `_` and
`-` only. **Case words** split each separator word further before a capital
that follows a lower-case letter or a digit (`modelId` → `model`, `Id`), and
before the last capital of an acronym followed by a lower-case letter
(`HTTPStatus` → `HTTP`, `Status`).

- **DS1 digit runs:** a run of 4 or more consecutive digits (dates, ids,
  phone numbers, IPv4 octets written as one run); 6 or more digits in one
  segment (`peer_192_0_2_17`); 8 or more digits in the whole path (an
  address spread over segments, `a192.b0.c2.d17`).
- **DS2 hex runs:** a maximal run of 8 or more hexadecimal characters in a
  segment, containing at least one digit and one letter (hashes, UUID
  fragments, keys). Case boundaries do not break a run.
- **DS3 mixed words:** a separator word of 6 or more characters containing
  both digits and letters (random tokens almost always contain digits), or a
  digit run with a letter directly before and after it (`q3m`, `utf8Value`).
  Separator words rather than case words, so a token cannot hide its digits
  behind case changes.
- **DS4 long or high-entropy words:** a case word longer than 24 characters,
  or a case word of 16 or more characters whose Shannon entropy is at least
  3.5 bits per character.
- **DS5 known secret shapes:** `ah_domain_types::secret_patterns::contains_secret`
  (the canonical detector shared by chat-history indexing and REST redaction)
  over the segment and over the whole path, so a token split across segments
  is caught too.
- **DS6 host-like paths:** two consecutive segments that read as a domain
  label followed by a top-level domain from a fixed list (`com`, `net`, `org`,
  `io`, `ai`, `dev`, `app`, `co`, the two-letter country codes), which is how
  an email or host name could be spelled within the grammar (`someone.example.com`).
  A `*` or a segment carrying `[]` is a structural position, not a label, so
  neither side of such a pair counts (`models[].id`, `*.com`, `ids.co[]`).
- **DS7 forbidden words:** a segment equal to (case-insensitive) `bearer`,
  `basic`, `password`, `passwd`, `secret`, `token`, `cookie`, `session_id`,
  `authorization` **followed by any further segment**. A field named `token`
  is a legitimate breakage location; a path that continues past it suggests a
  value being smuggled as structure.
- **DS8 letter noise:** the shapes of random letter-only tokens, which carry
  no digit for DS1-DS3 to find and are too short for DS4. A separator word
  with 6 or more letters, all capitals (base32); a separator word with 6 or
  more letters, at least a third of them capitals, whose case changes at
  least twice (`xQwErTy`); a mixed-case separator word with a case word of 1
  or 2 letters other than a short English or unit word (`a`, `i`, `v`, `x`,
  `y`, `z`, `id`, `at`, `up`, `of`, `in`, `to`, `by`, `is`, `on`, `or`, `no`,
  `as`, `an`, `am`, `be`, `do`, `go`, `if`, `it`, `me`, `my`, `we`, `us`,
  `ok`, `ms`, `ns`, `kb`, `mb`, `gb`, `tb`, `ip`, `os`, `ui`, `db`, `js`,
  `ts`), as in `SvqdetaN` → `Svqdeta`, `N`; a mixed-case separator word with
  a case word of 5 or more capitals (`speUIDYP`; member-name acronyms are
  shorter, `HTTP`, `URL`); a segment of 6 or more letters of which fewer than
  20 % are vowels (`aeiouy`).

A path is refused if any rule trips. The reason code names the first in this
order: DS5 (on each segment, then on the whole path), DS6, DS7, then DS1-DS4
and DS8 per segment, then DS1 on the whole path. DS1-DS4 and DS8 are all
`dynamic_segment`.

A known cost of DS6 is that a path ending in a member that spells a
country code after a plain segment (`model.id`, `limit.is`) is refused. No
current parser expects one; a parser that does names the parent member (or
the array, `models[].id`, which DS6 does not treat as a domain label).

These thresholds are design values. BI1 pins them with two corpus tests
(`crates/ah-breakage-report/tests/corpus.rs`): every field path the current
parsers can produce (the expected members of the three usage-body parsers in
`crates/ah-account-limits/src/bodies.rs`, and the 49 names of the header
table in `src/headers.rs`) passes, and at least 99.9 % of 10,000 generated
random tokens (lengths 8 to 64, alphabets base16, base32, base62 and
base64url) are refused. Either test failing is a reason to adjust a
threshold, recorded in this section with the measurement.

Measurements (BI1, 2026-10-23):

- DS1-DS7 as first specified (DS1 a run of 4 digits only; DS2 on words;
  DS3 and DS4 on case words; no DS8) refused about 87 % of a 10,000-token
  corpus (prototype measurement): short letter-only tokens pass every
  digit- and length-based rule, and case-boundary splitting breaks mixed-case
  tokens into words too short for DS3 and DS4. The identifier bound of 48
  bytes refused four names of the header table
  (`anthropic-ratelimit-unified-<w>-surpassed-threshold` for each of the
  four windows); it is 64 now.
- With the rules above, the BI1 corpus test (seed `0xb1c0_ffee`) refuses
  9,998 of 10,000 tokens (99.98 %); of the 7,170 tokens that fit the
  grammar, the detectors refuse 7,168 (99.97 %). A prototype of the same
  rules over 30 other seeds let through 3.0 tokens per 10,000 on average and
  8 at most. Every known parser path passes.

### Reject, never strip

A report that fails any step is **refused whole**. The service answers with a
Problem+JSON reason code, stores nothing of it, and logs no part of its
content.

- Stripping would keep the remainder of a report from a client that has just
  shown that its builder is wrong. If one field carried a secret, the others
  are suspect too.
- Stripping hides the client defect. A refusal returns a reason code that the
  client writes to its local log, so the operator and the maintainers can see
  that a builder misbehaves.
- A group built from stripped reports would merge breakages that were
  different, which corrupts the counts maintainers act on.
- The client pre-flight runs the same validator, so a correct client never
  sends a refusable report. A refusal is always a client defect or abuse, and
  losing that one report costs nothing.

The 422 body names the reason and the JSON pointer of the offending field
(`/changed_fields/1/path`), never its value. For `unknown_field` the pointer
names the enclosing object (`/client`), not the unknown member, whose name
is itself client data. The validator maps parse failures to its own reason
codes and never forwards a `serde_json` error message, which quotes the
offending input. The service counts refusals in a
per-reason counter (see [Observability](#observability)); it does not log the
pointer, the body, a prefix of it, or its hash.

### IP addresses

The client IP is used only in memory, for the per-IP rate limits. The limiter
is keyed by `HMAC-SHA-256(process key, ip)`, with a random key generated at
process start and never persisted, so not even the limiter's memory holds an
address, and an entry lives only as long as its limit's longest window (a
minute for the request limit, a day for the registration limits), plus at
most the minute between two sweeps.
The IP is never written to the database, never logged by the service, and
never part of a metric label.

What the HMAC covers decides what one client is. An IPv4 client is its full
address. An IPv6 client is its `/64` prefix (the first 8 octets): a `/64` is
the smallest block assigned to one subscriber's link, and a host on it can
pick any of 2^64 interface identifiers (privacy addresses, RFC 8981), so a
limit keyed by the full IPv6 address could be escaped by rotating them. An
IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) is the IPv4 client it maps. The
two inputs differ in length (4 and 8 octets), so no IPv4 client shares a key
with an IPv6 one.

The address is the TCP peer's (`ConnectInfo`, as the platform's other public
limits use). Behind the front proxy every peer is the proxy, so the service
takes the client address from `X-Forwarded-For` only when the peer is in its
configured `trusted-proxies` list, and otherwise uses the peer. Without that
rule the per-IP limits would either throttle the whole fleet as one address
or trust an address any client can forge. From a trusted peer the client is
the right-most `X-Forwarded-For` entry that is not itself a trusted proxy
(several header lines form one list, in order); an entry that is not an
address, an empty entry, or a header line that is not visible ASCII, met
before such an entry, makes the peer the client, so a client cannot hide the
entry its proxy appended and surface one of its own.

The ingest routes run with request logging that omits the client address
and every request header, and the deployment configures the front proxy to
log no client address either (BI7 verifies this live). The registration
endpoint stores no IP.

### Test obligations

Every one of the following is a named test (see the milestones). Fixtures are
invented: secrets are synthetic strings in the documented shapes of the
secret detector (for example `sk-ant-` followed by random characters
generated in the test), emails use `example.com`, and bodies are invented
JSON. No real response, token or address appears in any fixture.

- A report carrying, in an otherwise valid position: a synthetic API key, a
  JWT-shaped string, a cookie-shaped string, an email split across path
  segments, an IPv4 address, a URL with a query string, an HTML fragment, a
  JSON body pasted into a path, an unknown top-level field and an unknown
  nested field. Each is refused with its reason code, at both the client
  pre-flight and the service.
- After each refusal: no row was inserted into any table, the per-reason
  counter increased by one, and a byte scan of the captured service log and
  of a full `pg_dump` of the test database finds none of the fixture's
  marker strings (reporting only a count, so a failing test never prints the
  marker).
- An accepted report is stored and grouped, and the same scan of the database
  finds no byte sequence the report did not contain in an allowed field.

## Client

Serves: BI-AREQ2, BI-AREQ3, BI-AREQ4.

### Architecture

- **One sender per installation: the device daemon.** It holds the
  installation credential, the outbox and the local log. Processes that
  observe breakage but are not the daemon (the LLM proxy, `ah` CLI commands,
  the browser automation host) build a `BreakageEvent` and hand it to the
  daemon over its local REST API (`POST /api/v1/breakage-reports/outbox`, a
  local route accepting the GUI token or a validated REST credential, like
  the other SDS5 routes in `crates/ah-rest-server/src/data_auth.rs`). It
  does **not** accept a session capability token: that token is held by
  agent processes, and an agent must not be able to fill the operator's
  outbox with fabricated events sent under the operator's installation. If
  no daemon is reachable, the event is dropped. Breakage recurs, so a lost
  event costs nothing.
- **Events, not reports, cross process boundaries.** A `BreakageEvent` is the
  typed, pre-aggregation form: the report fields without `window_start`,
  `occurrences` and `client`. It is validated by the same
  rules (pre-flight) before it is accepted into the outbox.
- A self-hosted AH server (`ah server start`) is an installation too, with
  `component = "server"`, when its operator opts in on that host. As
  implemented (BI5b), only the device daemon installs an outbox; a server's
  outbox routes answer `503`, so this leg is still open.

### Builder

`ah_breakage_report::BreakageEvent::builder(subsystem, provider, collection_path, surface)`
takes the variant (default `unknown`), the error class and changed fields
built from parser-side knowledge (`ChangedField::expected(path, Expected::Number)
.observed(Observed::String)`, which yields a `FieldChange` whose path is a
`FieldPath`, not a string). The path is built segment by segment through
`FieldPath::push_key`, `push_dynamic` and `push_array`, which apply the
collapsing rules. `FieldPath` has no constructor from an arbitrary string,
and `push_key` takes a `&'static str`: a member name from the parser's source
or its static header table, never a key read out of a response at run time
(rule 3 of [Field paths](#field-paths), enforced by the compiler; a doctest
pins that a `String` does not compile). Nothing in the builder accepts a
body, a header value or a DOM node.

`build()` sorts the changed fields by path; where collapsing made two paths
equal it keeps the entry first in `(path, expected, observed)` order, so the
result does not depend on the order the parser added them; it keeps at most
16 (the first in path order, flagged `changed_fields_truncated`). It drops a
`component_version` that does not fit the version grammar or is given on
another collection path than `agent_output`. It then runs the real
validator (`validate_report_at`) over a probe report made of the event and a
fixed valid envelope, and refuses the event (`BuildError::Refused` with the
`Rejection`) if the validator does: an unregistered tuple, changed fields
that disagree with the error class, a path shape the collection path does
not accept. So an event that exists yields only reports the validator
accepts, given the envelope the aggregator supplies (a grammar-checked
`ReportingClient`, an hour formatted by the crate, a power of ten).

### Aggregation

The outbox aggregates events in memory by the **aggregation key**: the group
key fields plus the hour (`window_start`) and the client fields. Each key
holds a count. A key sends at most two reports for its hour:

- **The early report.** The first event of a key that is new in its hour is
  reported at once, after a random delay of 0 to 5 minutes, as a report with
  `occurrences = 1`. A provider change breaks every installation at once, and
  the early report puts it on the triage surface minutes after it starts
  instead of after the hour ends. The service keeps no time finer than the
  hour (see [Storage](#storage)), so the send time is not recorded.
- **The hour report.** At the end of each hour (plus a random delay of 0 to 10
  minutes, so installations do not report on the same second), every key
  whose count rounded down to a power of ten exceeds `1` becomes one report
  whose `occurrences` is that rounded count. A key that saw fewer than 10
  events sends nothing more: its early report already carries its count.

Both reports have the same natural key; the service counts the hour report as
a raise of the early one, not as a second report (see
[Rate limits and suppression](#rate-limits-and-suppression)).

Bounds:

- at most **32** distinct aggregation keys per hour. With an early and an hour
  report per key that is at most 64 reports, which keeps a full hour inside
  the service's per-installation hourly limit of 80. Events for a new key
  beyond that are counted in a local `overflow` counter and dropped;
- at most **256** unsent reports held. When full, the oldest is dropped and
  logged locally as `dropped_queue_full`;
- the outbox is in memory. A daemon restart loses the current hour's counts,
  which is acceptable for the same reason a lost event is.

`ah_breakage_report::HourlyAggregator` implements the counting and the
bounds with an injected `Clock`, and yields a key's early report from the
`record` that creates the key; the random delays and the sending are the
client runtime's (BI5, the early report BI8). A window closes on the first `record` after its hour
has ended or on `close_elapsed()`; each key becomes a report validated with
the closing time as the clock and queued, in group-key order, so the same
events at the same clock readings give byte-identical reports. A report the
validator refuses at closing (a window more than 7 days old, after a long
suspend) is counted (`refused_at_close`) and dropped. If the clock goes back
into an earlier hour, events count in the open window; a closed hour is never
reopened. Reports dropped from a full queue are kept for the local log
(`take_dropped`, at most 256).

### Sending

- `POST` the reports one at a time, at least 2 seconds apart, which keeps a
  full hour of one installation under the per-IP limit. On a transport
  error or a 5xx, retry with exponential backoff from 1 minute to 1 hour,
  with jitter, for at most 24 hours, resending the same bytes (a retry that
  did reach the service is a `duplicate`, not a second report).
- `429` and `503`: wait for `Retry-After` (at most 24 hours), then retry.
- `400`, `413`, `415`, `422`, `410`: drop and log the reason. Never retry.
- `401` with `installation_credential_invalid` or
  `installation_credential_missing`: stop sending and show it in `status`,
  as for a revocation. These mean the local credential file is damaged.
- `401` with `installation_unknown` (the service deleted an idle
  installation): re-register once, if consent is still valid, then resend.
- `403` with `installation_revoked`: stop sending, log it, and show it in
  `ah breakage-reports status`. Sending resumes only after the operator runs
  `ah breakage-reports enable` again, which registers a new installation.

### Local log

Every report the client sent, and every report it dropped with its reason, is
appended to `$STATE/agent-harbor/breakage-reports/log.jsonl`, one JSON object
per line: the exact report bytes that were sent (or would have been), the
time (to the second; the file never leaves the host), and the outcome
(`accepted`, `duplicate`, or the refusal reason). The file is capped at 1 MiB and rotated once
(`log.jsonl.1`). It holds nothing the report did not, so it is as
non-sensitive as the report.

### Installation credential

`$STATE/agent-harbor/breakage-reports/installation.json`, mode `0600`, holds
the installation token (see [Authentication](#authentication-installation-credentials))
and the consent receipt (the consent text version and the date). It is not
stored in `accounts.toml` or the credential vault: it can only submit reports
and delete itself, and keeping it out of the vault keeps the vault's sync and
threat model unchanged. It is never sent anywhere but the configured
endpoint.

### Configuration keys

A new top-level `[breakage-reports]` section. Not under `[telemetry]`, whose
`[telemetry.otel]` table
[OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)
claims for OTLP export with different consent semantics. The types go in a new
`crates/ah-config-types/src/breakage_reports.rs` in the style of
`experimental.rs` (`Option<bool>`, kebab-case, `deny_unknown_fields`,
`schemars::JsonSchema`), and the keys are added to
[Configuration.md](Configuration.md), `configuration-keys-inventory.md` and
the generated schema (`just regen-config-schema`).

```toml
[breakage-reports]
# Send breakage reports to the Agent Harbor maintainers. Off by default.
# Set by `ah breakage-reports enable`, which also records consent; a value of
# true without a consent receipt sends nothing.
enabled = false
# Build, aggregate and log reports, but never send them.
dry-run = false
# The ingest endpoint. Defaults to the maintainers' hosted service.
# endpoint = "https://<hosted ingest origin>/api/v1/breakage-reports"
# Subsystems allowed to report; default: all registered.
# subsystems = ["account-limits"]
```

`enabled`, `dry-run`, `endpoint` and `subsystems` are registered as
**security-critical keys** (`security_critical_keys!` in
`crates/ah-config-types/src/policy_floor.rs`). Under ordinary precedence the
repository scopes rank above the user scope, so a repository's
`.agents/config.toml` could otherwise turn reporting on (directly, or with
`dry-run = false` over the operator's `dry-run = true`), or point the
endpoint (and with it the installation token) at its own server. The
declarations use the macro's existing lattices:

- `enabled`: `Monotonicity::BoolSafe(false)` with
  `AbsentFloor::SafeValueIsTheDefault`, so an untrusted (repository) scope
  can turn reporting off but its `true` is clamped to the trusted scopes'
  value;
- `dry-run`: `Monotonicity::BoolSafe(true)` with
  `AbsentFloor::LowerScopeStands` (its default `false` is not the safe
  value), so an untrusted scope can turn a dry run on, never off over a
  trusted `true` (added in BI5; the first draft named three keys);
- `endpoint`: `Monotonicity::TrustedScopesOnly`, so an untrusted scope's
  value is ignored (reported as `UntrustedValueIgnored`) and the trusted
  value, or the compiled-in default, stands;
- `subsystems`: `Monotonicity::GrowIsRelaxing` with
  `AbsentFloor::LowerScopeStands` (the default is every registered subsystem,
  the widest list), so an untrusted scope may only remove entries.

Until the hosted ingest origin is decided (Open Question 1), there is no
compiled-in endpoint (`ah_config_types::breakage_reports::DEFAULT_ENDPOINT`
is `None`): without a trusted `endpoint` the gate answers `no_endpoint` and
nothing is sent. The client accepts only an `https://` endpoint, or
`http://` to a loopback host, without credentials, query or fragment.

The floor is not applied by the generic configuration loader: each consumer
of a security-critical key resolves it through
`policy_floor::apply_policy_floor` with the per-scope history, as
`crates/ah-credentials/src/config.rs` and `crates/ah-cli/src/security_floor.rs`
do. The client's `ConsentGate` is that consumer for these four keys
(through `ah_config_types::breakage_reports::resolve_breakage_reports`), and
no other code reads them.

**Administrator force-off.** The administrator pins the key in the system
file (or the organization's database layer, which uses the same
mechanism; [Non-overridable pins](Configuration.md#non-overridable-pins-generalized)):

```toml
# /etc/agent-harbor/config.toml
[breakage-reports]
enabled = false
enforced = ["breakage-reports.enabled"]
```

`ah breakage-reports enable` then refuses with the existing message form
("cannot change 'breakage-reports.enabled': it is enforced by system
configuration"), as `ah daemon remote-tasks enable` does
(`run_remote_tasks` in `crates/ah-cli/src/daemon/modes.rs`). There is no
force-on: consent is per operator and cannot be given by an administrator.

**Kill switch.** `AH_DISABLE_BREAKAGE_REPORTS` set to any value disables
reporting in that process, in the style of `AH_DISABLE_KEYCHAIN_FALLBACK`. It
is read by hand: the automatic `AH_*` mapping (`env_overlay` in
`crates/config-core/src/env.rs`) does not map nested keys. It can only
disable. `DO_NOT_TRACK=1` is honored the same way (any value other than
empty, `0` or `false`; Open Question 5).

### `ah breakage-reports`

A new top-level command group, `Commands::BreakageReports` in
`crates/ah-cli/src/lib.rs`, modelled on `ModeVerb` and `run_remote_tasks`.

```
ah breakage-reports <COMMAND>

DESCRIPTION: Opt in to, preview and audit breakage reports sent to the Agent Harbor maintainers

COMMANDS:
  status                      Show whether reporting is on, why (config, enforcement,
                              kill switch, consent), the endpoint and the outbox size
  enable                      Show the consent text, ask for confirmation, register an
                              installation and set breakage-reports.enabled
  disable                     Set breakage-reports.enabled to false and delete the
                              installation on the service and locally
  preview                     Print the reports the outbox would send now, exactly
  log                         Print the local log of sent and dropped reports

OPTIONS:
  --json                      Machine-readable output (status, preview, log)
  --yes                       Accept the consent text non-interactively (enable)
  --example                   With preview: print an invented sample report
  --keep-log                  With disable: keep the local log (deleted by default
                              together with the credential)
```

`enable` prints this consent text and asks `[y/N]`; the text carries a
version, recorded in the consent receipt, and a change of text requires
consent again:

> Agent Harbor can send breakage reports to the Agent Harbor maintainers when a
> provider integration stops working, for example when a provider's usage
> page changes shape. A report names the integration, the kind of failure,
> the names of the fields that changed, your Agent Harbor version and your
> operating system family. It never contains response or request contents,
> prompts, tokens, cookies, account names, email addresses or usage numbers.
> Reports are sent with a random installation key that is not linked to your
> account. `ah breakage-reports preview` shows what would be sent,
> `ah breakage-reports log` shows everything that was sent, and
> `ah breakage-reports disable` turns reporting off and deletes the
> installation key on the service. Send breakage reports?

`--yes` exists for provisioning scripts the operator writes. It is still the
operator's consent, recorded the same way. The WebUI and the Electron app may
offer the same toggle later; they show the same text and call the same daemon
route.

## Service

Serves: BI-AREQ1, BI-AREQ2, BI-AREQ7, BI-AREQ8.

### Endpoints

Ingest origin (public):

| Method | Path                                          | Auth                  | Purpose                                                                         |
| ------ | --------------------------------------------- | --------------------- | ------------------------------------------------------------------------------- |
| POST   | `/api/v1/breakage-reports/installations`      | none (per-IP limited) | Register an installation; returns its token once.                               |
| DELETE | `/api/v1/breakage-reports/installations/self` | installation token    | Delete this installation (opt-out). Idempotent: `204` also when already gone.   |
| POST   | `/api/v1/breakage-reports`                    | installation token    | Submit one report. Idempotent by its natural key (see [Responses](#responses)). |

The routes follow the platform conventions (Platform-API.md: typed request
and response schemas in the generated OpenAPI 3.1 document, RFC 9457
Problem+JSON errors with `request_id`) with one deliberate deviation: the
report route takes no `Idempotency-Key`, because its natural key already
makes it idempotent and a client-chosen key would be a free-form value on
every report. There is no list or
read route on the ingest origin: an installation cannot read anything back,
not even its own reports, which removes enumeration from the public surface.

### Authentication: installation credentials

Serves: BI-AREQ7, BI-AREQ8.

Decision: a **pseudonymous installation credential** issued at opt-in, not a
scoped platform token.

- A `breakage-reports:write` scope on a platform token would require a
  platform account. Most AH installations run without one (the open-source
  daemon needs none, and `ah login` requires an explicitly chosen server), so
  such a design would exclude most of the fleet. It would also tie every
  report to an account and its email, against BI-AREQ7.
- A credential-free endpoint would leave no unit to rate-limit, revoke or
  count as a distinct reporter, against BI-AREQ4 and BI-AREQ8.
- `ah-device-id` (`crates/ah-device-id`) is not used: it is derived from the
  host's machine id and the OS user, stable across reinstalls, so it is a
  hardware-linked pseudonym, and sending it would let the service link an
  installation to the same machine's other activity. The installation id is
  random and unrelated to it.

Registration: `POST /api/v1/breakage-reports/installations` with body
`{ "schema_version": 1 }` and nothing else (a closed schema too). The service
generates a random 128-bit `installation_id` and a random 256-bit secret,
stores the id, `SHA-256(secret)`, and the registration date (a date, not a
time), and returns `201`:

```json
{ "token": "ahbr1.6f1d0c2a9b8e4d7f8a0b1c2d3e4f5a6b.<43 base64url characters>" }
```

The token is sent as `Authorization: Bearer ahbr1.<id>.<secret>`. The service
looks the id up and compares `SHA-256(secret)` in constant time. The secret is
never stored and never logged. A secret of 256 random bits needs no slow hash.

Revocation:

- by the installation itself: `DELETE …/installations/self` deletes the row
  (see [Retention](#retention-and-deletion));
- by the maintainers, for abuse: `POST /operator/v1/breakage/reporters/{reporter_hash}:revoke`
  with a reason (see [Triage surface](#triage-surface)). A `SECURITY DEFINER`
  database function owned by `breakage_owner` finds the installation by
  recomputing the reporter hashes of the current and previous epoch, marks it
  `revoked`, and returns only whether it found one; the service answers that
  installation's later requests `403 installation_revoked`. The maintainers
  and the triage login never see an installation id or an epoch key. "The
  current and previous epoch" are, in the function, the two most recent
  epochs whose key still exists: keys are destroyed 30 days after their epoch
  ends, so at any time in epoch `n` only `n` and `n - 1` hold one, and the
  database needs no clock of the service's. A second revocation of the same
  installation keeps the first one's time and cause;
- by inactivity: an installation with no report for 180 days is deleted. Its
  next request gets `401 installation_unknown`, and a client whose consent is
  still valid re-registers.

### Rate limits and suppression

Serves: BI-AREQ4, BI-AREQ8.

| Limit                                     | Value (design)                | Where kept                                      | Answer                 |
| ----------------------------------------- | ----------------------------- | ----------------------------------------------- | ---------------------- |
| Per IP, all breakage routes, pre-auth     | 60 requests per minute        | in memory, per process                          | `429` + `Retry-After`  |
| Per IP, registration                      | 3 per hour, 10 per day        | in memory, per process                          | `429` + `Retry-After`  |
| Per installation, reports                 | 80 per hour, 400 per day      | Postgres (counters on the installation row)     | `429` + `Retry-After`  |
| Per installation, new groups              | 20 new groups per day         | Postgres                                        | `429` + `Retry-After`  |
| Per (installation, group, `window_start`) | 1 counted report, raised only | Postgres (unique index on the raw report table) | `202` with `duplicate` |
| Body size                                 | 8 KiB, enforced while reading | per request                                     | `413`                  |

- The per-IP limits reuse `platform/crates/ah-auth/src/rate_limit.rs`. It is
  a sliding log keyed by `IpAddr` with an injectable `ManualClock`, which
  fits, but it returns no retry time (callers answer a bare `429` today) and
  other callers fold non-IP keys into synthetic IPv6 addresses
  (`PublicEndpoint::key` in `ah-platform-api/src/auth_handlers.rs`). BI2b
  extends it without changing existing behavior: a generic
  `KeyedRateLimiter<K: Hash + Eq>` with `RateLimiter` kept as the `IpAddr`
  instantiation (this service keys it by the HMAC of the address, see
  [IP addresses](#ip-addresses)), and a `check` that returns the time until the oldest entry
  leaves the window, which becomes `Retry-After`.
- The per-IP limits key IPv6 clients by their `/64` and IPv4 clients by the
  full address (see [IP addresses](#ip-addresses)).
- The per-IP limiter's memory is bounded: each of its two logs (every
  request; accepted registrations) holds at most 200,000 clients between
  sweeps, and a request from a client a full log does not know answers `429`
  with `Retry-After` until the next sweep (at most a minute) instead of
  growing the map. Only more distinct clients than that within one minute
  reach the cap; the clients already tracked keep their own budgets.
- The per-IP limits are per process. With several replicas the effective
  limit is multiplied by the replica count. That is acceptable for a
  pre-auth shield whose state must not be persisted (see
  [IP addresses](#ip-addresses)). The per-installation limits, which must hold
  across replicas, live in Postgres.
- The limits are derived from the client's bounds: at most 32 keys per hour,
  each with an early and an hour report (see [Aggregation](#aggregation)), is
  64 reports, under the hourly limit of 80 with room for retries. The daily
  limit of 400 holds eight keys that break all day.
- A second report for the same (installation, group, hour) whose
  `occurrences` is larger than the stored one is the key's hour report
  raising its early report: it is answered
  `202 { "disposition": "accepted" }`, replaces the stored `occurrences`, adds
  the difference to the group and daily counts, adds no report and no
  reporter, and runs no status rule. Any other second report (a retry of the same bytes, or a report
  with an equal or smaller `occurrences` after a client restart) is answered
  `202 { "disposition": "duplicate" }` and changes no count. A correct client
  sends at most two reports per key per hour, the second larger than the
  first, so a duplicate only absorbs retries, restarts and misbehaving
  clients, and an hour is counted once at its largest reported count.
- A duplicate counts against the per-installation hourly and daily limits
  like any other request, so resending cannot be used to probe for free.
- A report refused by the hourly or daily limit changes no counter (its
  counter transaction rolls back), so the full window stays exactly full until it
  ends, and `Retry-After` is the time to the end of that hour or day of the
  service clock (the day when both are full). A report refused by the
  new-group limit still counts as a request, like a duplicate: otherwise a
  client at that limit could learn for free whether a shape already has a
  group (known shapes are accepted, unknown ones refused). A report to an
  existing group is never refused by the new-group limit.
- The per-IP registration limits count only registrations whose body
  passed its checks; a refused body creates nothing and costs only the
  request limit. A per-IP `Retry-After` is the time until enough recorded
  requests leave their window, rounded up to whole seconds.

### Responses

| Status | When                                                                                         | Body                                           |
| ------ | -------------------------------------------------------------------------------------------- | ---------------------------------------------- |
| `202`  | Report accepted or raised, or a second report for the same natural key (`duplicate`)         | `{ "disposition": "accepted" \| "duplicate" }` |
| `201`  | Installation registered                                                                      | `{ "token": "…" }`                             |
| `204`  | Installation deleted                                                                         | none                                           |
| `400`  | Not JSON, or a member repeated in one object (`malformed_json`)                              | Problem+JSON                                   |
| `401`  | `installation_credential_missing`, `installation_credential_invalid`, `installation_unknown` | Problem+JSON                                   |
| `403`  | `installation_revoked`                                                                       | Problem+JSON                                   |
| `410`  | `schema_version_retired`                                                                     | Problem+JSON                                   |
| `413`  | `body_too_large`                                                                             | Problem+JSON                                   |
| `415`  | `unsupported_media_type` (anything but `application/json`)                                   | Problem+JSON                                   |
| `422`  | Any allow-list refusal, with its reason and JSON pointer                                     | Problem+JSON                                   |
| `429`  | `rate_limited`                                                                               | Problem+JSON + `Retry-After`                   |
| `503`  | `ingest_paused` (the service's own switch, for incidents)                                    | Problem+JSON + `Retry-After`                   |

Problem types use the platform form `about:blank#<reason>`. The 422 reasons
are: `unknown_field`, `missing_field`, `invalid_type`,
`schema_version_unsupported`, `unregistered_subsystem`,
`unregistered_provider`, `unregistered_collection_path`,
`unregistered_surface`, `unregistered_variant`, `invalid_enum_value`,
`field_too_long`, `too_many_items`, `invalid_charset`, `invalid_field_path`,
`unsorted_or_duplicate_fields`, `dynamic_segment` (DS1-DS4, DS8),
`secret_detected` (DS5), `host_like_path` (DS6), `forbidden_word` (DS7),
`inconsistent_report`, `timestamp_out_of_range`,
`occurrences_out_of_range`. A refusal never echoes the refused value.

The natural key includes the installation, so one installation can never
make another's report a `duplicate`.

## Storage

Serves: BI-AREQ1, BI-AREQ4, BI-AREQ5, BI-AREQ7, BI-AREQ9.

### Database and roles

`ah-breakage-ingest` owns a dedicated Postgres database with three roles,
mirroring the platform's role model at a smaller scale:

- `breakage_owner` (NOLOGIN) owns the tables and the `SECURITY DEFINER`
  revocation function; migrations run as a migration login that is a member
  of it (see [Implementation](#implementation));
- `breakage_ingest` (LOGIN): `SELECT, INSERT, UPDATE, DELETE` on
  `breakage_installations` (`DELETE` for opt-out); `SELECT, INSERT, UPDATE`
  on the group, daily, reporter, raw-report and rejection tables; `SELECT,
INSERT` on `breakage_reporter_epochs` (it creates the epoch covering a
  report's hour when none exists); `SELECT, INSERT, UPDATE` on
  `breakage_metric_counters` and `EXECUTE` on
  `breakage_record_automatic_status_change` (BI4); nothing on the notes,
  nothing on the audit log itself;
- `breakage_triage` (LOGIN): `SELECT` on the group, daily, reporter, note and
  rejection tables; `UPDATE` on the group status and issue columns; `INSERT`
  on notes; `SELECT, INSERT, UPDATE` on `breakage_request_idempotency`
  (BI3); `SELECT` on `breakage_metric_counters` (BI4); `EXECUTE` on the
  revocation function; **nothing** on
  `breakage_installations`, `breakage_reporter_epochs` or `breakage_reports`,
  so the maintainers' plane can read neither a secret hash, an installation
  id nor an epoch key;
- the retention worker connects as `breakage_owner` through a separate
  maintenance login used only by the job (a member of `breakage_owner`; the
  job issues `SET ROLE breakage_owner`, BI4).

The ingest and triage processes use different logins (see
[Running the service](#running-the-service)), so a defect in the public
ingest path cannot write a note or change a status, and a defect in the
triage path cannot read installation rows.

### Schema sketch

```sql
-- One row per opted-in installation. No IP, no account, no email.
CREATE TABLE breakage_installations (
    id              UUID PRIMARY KEY,
    secret_sha256   BYTEA NOT NULL CHECK (octet_length(secret_sha256) = 32),
    registered_on   DATE NOT NULL,
    last_report_on  DATE,
    reports_hour    TIMESTAMPTZ,            -- start of the counted hour
    reports_in_hour INTEGER NOT NULL DEFAULT 0,
    reports_day     DATE,
    reports_in_day  INTEGER NOT NULL DEFAULT 0,
    new_groups_day  DATE,
    new_groups_in_day INTEGER NOT NULL DEFAULT 0,
    revoked_at      TIMESTAMPTZ,
    revoke_reason   TEXT CHECK (revoke_reason IN ('abuse', 'operator_request'))
);

-- Rotating keys for distinct-reporter hashes.
CREATE TABLE breakage_reporter_epochs (
    epoch           INTEGER PRIMARY KEY,
    hmac_key        BYTEA CHECK (hmac_key IS NULL OR octet_length(hmac_key) = 32),
    starts_at       TIMESTAMPTZ NOT NULL,
    ends_at         TIMESTAMPTZ NOT NULL,
    key_destroyed_at TIMESTAMPTZ           -- hmac_key set to NULL at this time
);

CREATE TABLE breakage_groups (
    id                 UUID PRIMARY KEY,
    group_key          BYTEA NOT NULL UNIQUE CHECK (octet_length(group_key) = 32),
    subsystem          TEXT NOT NULL,
    provider           TEXT NOT NULL,
    collection_path    TEXT NOT NULL,
    surface            TEXT NOT NULL,
    variant            TEXT NOT NULL,
    error_class        TEXT NOT NULL,
    shape_fingerprint  TEXT NOT NULL CHECK (shape_fingerprint ~ '^[0-9a-f]{32}$'),
    changed_fields     JSONB NOT NULL,      -- the validated changed_fields array
    status             TEXT NOT NULL DEFAULT 'open'
                       CHECK (status IN ('open', 'acknowledged', 'resolved', 'ignored', 'regressed')),
    status_changed_at  TIMESTAMPTZ NOT NULL,
    status_changed_by  TEXT,                -- operator subject, NULL when automatic
    reporters_by_epoch JSONB NOT NULL DEFAULT '{}',  -- {"<epoch>": {"all": n, "established": n}}, folded in at key destruction
    fixed_in_version   TEXT,                -- set when resolving, optional
    ignored_until      TIMESTAMPTZ,
    issue_url          TEXT CHECK (issue_url IS NULL OR (issue_url ~ '^https://[^?#[:space:]]+$'
                                          AND char_length(issue_url) BETWEEN 9 AND 508)),
    regression_count   INTEGER NOT NULL DEFAULT 0,
    first_seen_at      TIMESTAMPTZ NOT NULL,  -- earliest window_start (whole hour)
    last_seen_at       TIMESTAMPTZ NOT NULL,  -- latest window_start (whole hour)
    occurrences        BIGINT NOT NULL,
    reports            BIGINT NOT NULL
);
CREATE INDEX ON breakage_groups (status, last_seen_at DESC);
CREATE INDEX ON breakage_groups (subsystem, provider, surface);

-- Per-day, per-version breakdown.
CREATE TABLE breakage_group_daily (
    group_id     UUID NOT NULL REFERENCES breakage_groups (id) ON DELETE CASCADE,
    day          DATE NOT NULL,
    app_version  TEXT NOT NULL,
    component    TEXT NOT NULL,
    os_family    TEXT NOT NULL,
    component_version TEXT NOT NULL DEFAULT '',
    occurrences  BIGINT NOT NULL,
    reports      BIGINT NOT NULL,
    PRIMARY KEY (group_id, day, app_version, component, os_family, component_version)
);

-- Distinct reporters per group, per epoch. reporter_hash is
-- HMAC-SHA-256(epoch key, installation id), truncated to 16 bytes.
CREATE TABLE breakage_group_reporters (
    group_id       UUID NOT NULL REFERENCES breakage_groups (id) ON DELETE CASCADE,
    epoch          INTEGER NOT NULL REFERENCES breakage_reporter_epochs (epoch),
    reporter_hash  BYTEA NOT NULL CHECK (octet_length(reporter_hash) = 16),
    established    BOOLEAN NOT NULL,       -- installation registered >= 72 h before
    first_seen_on  DATE NOT NULL,
    PRIMARY KEY (group_id, epoch, reporter_hash)
);

-- Accepted reports, kept 30 days, for idempotency. The natural key is the
-- primary key; the epoch is the one containing window_start, so a resend
-- always hashes to the same reporter.
CREATE TABLE breakage_reports (
    group_id       UUID NOT NULL REFERENCES breakage_groups (id) ON DELETE CASCADE,
    epoch          INTEGER NOT NULL,
    reporter_hash  BYTEA NOT NULL,
    window_start   TIMESTAMPTZ NOT NULL,
    received_on    DATE NOT NULL,
    app_version    TEXT NOT NULL,
    occurrences    INTEGER NOT NULL CHECK (occurrences IN (1, 10, 100, 1000)),
    PRIMARY KEY (group_id, epoch, reporter_hash, window_start)
);

-- Operator-authored notes on a group.
CREATE TABLE breakage_group_notes (
    id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    group_id    UUID NOT NULL REFERENCES breakage_groups (id) ON DELETE CASCADE,
    author      TEXT NOT NULL,             -- operator subject
    body        TEXT NOT NULL CHECK (char_length(body) BETWEEN 1 AND 4000),
    created_at  TIMESTAMPTZ NOT NULL
);

-- Refusal counters, by day and reason. Nothing else about a refused report.
CREATE TABLE breakage_rejections_daily (
    day     DATE NOT NULL,
    reason  TEXT NOT NULL,
    count   BIGINT NOT NULL,
    PRIMARY KEY (day, reason)
);
```

No table has a column for an IP address, an account, an email, a device id or
a free-text field written by a client. The only free text is
`breakage_group_notes.body` and `issue_url`, written by maintainers.

The raw report table stores `reporter_hash`, never the installation id: a
report row cannot be joined to an installation once its epoch key is
destroyed, and the installation table holds no group reference.

### Grouping and aggregation

- **Shape fingerprint:** the service computes
  `hex(SHA-256("ahbr-shape-v1\n" ‖ canonical changed_fields))[0..32]`, where
  the canonical form is one line `path\texpected\tobserved`, terminated by
  `\n`, per entry in the validated (sorted) order. A report with no changed
  fields gets the fingerprint of the empty list (the prefix alone:
  `e4b7cf5404ae65f74f960034ac7d800c`). The client computes it with the same
  function (`ah_breakage_report::shape_fingerprint` over a `ValidatedReport`,
  `event_shape_fingerprint` over a built event) for its aggregation key and
  its preview. The spec example's fingerprint is
  `43f5cd0e8ed0b58a6379379381184972`.
- **Group key:** `SHA-256` over the canonical tuple
  `(subsystem, provider, collection_path, surface, variant, error_class, shape_fingerprint)`,
  each field followed by `\n` (32 bytes; `ah_breakage_report::group_key`).
  None of these fields can hold `\t` or `\n`, so both encodings are
  unambiguous. Both functions take only validated values, and the golden
  vectors in `tests/fingerprint.rs` pin them: changing either regroups every
  breakage.
- **Accepting a report** runs in two transactions. The first holds only the
  per-installation request counters. The second holds everything else: the
  insert into `breakage_reports` (a conflict on the primary key raises the
  stored `occurrences` when the report's is larger, and the group and daily
  rows then take only the difference; otherwise it is `duplicate`, and the
  transaction changes nothing else, see
  [Rate limits and suppression](#rate-limits-and-suppression)); the upsert of
  the group (`occurrences += n`, `reports += 1`, `first_seen_at` and
  `last_seen_at` from `window_start`); the upsert of the daily row; the
  insert of the reporter row (`ON CONFLICT DO NOTHING`); the new-group
  counter; and the regression rule below. The reporter hash uses the key of
  the epoch that contains `window_start`. No stored time is finer than an
  hour, except the maintainers' own status and note times.

  The counters are a transaction of their own because their `UPDATE` takes
  the installation row's lock, and Postgres holds a row lock until `COMMIT`.
  In one transaction every concurrent report from an installation therefore
  queued behind the first for the whole accept, and the concurrency the
  limits declare was never actually served. Two consequences follow, and
  both are deliberate:
  - A request is counted when it is admitted, not when its report is
    stored. If the second transaction fails -- a lost connection, a
    Postgres error, a crash -- the request stays counted with nothing
    stored. A rate limit may overcount the truth but must never undercount
    it, so this is the safe direction; the alternative is the serialization
    above.
  - The new-group limit is enforced by the `UPDATE` of `new_groups_in_day`
    itself, which carries the limit in its `WHERE`, and not by the count
    the first transaction read. Postgres serializes concurrent writers on
    that single statement, so the cap stays exact with no lock spanning the
    accept. When the `UPDATE` matches no row the second transaction rolls
    back, so the group it had just created does not survive, while the
    first transaction's request counters remain -- which is what the
    no-free-oracle rule above already requires of a new-group refusal.

- **Occurrence sums** are sums of lower bounds (each report contributes a
  power of ten), so the triage surface labels them "at least".
- **Distinct reporters** of a group are the reporter rows of the current and
  previous epoch: `distinct_reporters` (all) and
  `distinct_established_reporters` (those registered at least 72 hours before
  they first reported to the group). Epochs last 30 days; an epoch's key is
  destroyed (set to NULL) 30 days after the epoch ends, and its reporter rows
  are deleted with it, after their counts have been folded into a
  `reporters_by_epoch` summary on the group (a plain count per epoch). So two
  reports from one installation can be linked for at most 60 days.

### Lifecycle

```mermaid
stateDiagram-v2
    [*] --> open: first report
    open --> acknowledged: maintainer
    open --> resolved: maintainer
    open --> ignored: maintainer
    acknowledged --> resolved: maintainer
    acknowledged --> ignored: maintainer
    resolved --> regressed: report matching the reopen rule
    regressed --> acknowledged: maintainer
    regressed --> resolved: maintainer
    ignored --> open: ignored_until passes and a new report arrives
    regressed --> ignored: maintainer
    resolved --> open: maintainer
    ignored --> open: maintainer
```

**Regression rule.** A report reopens a `resolved` group as `regressed`
(`regression_count += 1`, `status_changed_by = NULL`) when:

- the group has a `fixed_in_version`, and the report's `app_version` is that
  version or later (semantic version order). Reports from older versions keep
  counting but do not reopen: old installations are expected to keep
  breaking; or
- the group has no `fixed_in_version`, and the report's `window_start` is more
  than 24 hours after `status_changed_at` (reports already in flight when the
  group was resolved do not reopen it).

An `ignored` group never reopens while `ignored_until` is in the future or
unset; when `ignored_until` passes, the next report moves it to `open`.

As implemented (BI4): both automatic changes run in the accept transaction
of an accepted report (never a duplicate), under the group's row lock, at
the service clock's whole hour, with `status_changed_by = NULL`; "passes"
means `ignored_until <= now`; a reopened group loses `ignored_until`, a
regressed one keeps `fixed_in_version`. Each writes one
`breakage_status_change` audit row through the `SECURITY DEFINER` function
`breakage_record_automatic_status_change`, under the fixed actor
`system:breakage-ingest`, with `"automatic": true` and the rule
(`regression` or `ignored_until_passed`) in the detail.

## Triage surface

Serves: BI-AREQ1, BI-AREQ5, BI-AREQ8.

### Operator REST

Triage origin (internal, the operator plane). All routes are under
`/operator/v1/breakage`, follow the platform conventions (lists as
`{ items, next_cursor }` with `?cursor=&limit=`, Problem+JSON,
`Idempotency-Key` on mutations), and accept a `POST` fallback for each
`PATCH` (Operator-Console-PRD.md §11.2).

| Method | Path                                                     | Permission        | Purpose                                                                                                                                                                                                   |
| ------ | -------------------------------------------------------- | ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| GET    | `/operator/v1/breakage/groups`                           | `breakage.read`   | List groups. Filters: `status`, `subsystem`, `provider`, `collection_path`, `surface`, `error_class`, `app_version`, `seen_since`. Sort: `last_seen` (default), `first_seen`, `reporters`, `occurrences`. |
| GET    | `/operator/v1/breakage/groups/{id}`                      | `breakage.read`   | One group: fields, counts, distinct reporters (all and established), daily per-version breakdown, notes, status history from the audit log.                                                               |
| PATCH  | `/operator/v1/breakage/groups/{id}`                      | `breakage.triage` | Change `status` (with `fixed_in_version` when resolving, `ignored_until` when ignoring) and `issue_url`.                                                                                                  |
| POST   | `/operator/v1/breakage/groups/{id}/notes`                | `breakage.triage` | Add a note.                                                                                                                                                                                               |
| GET    | `/operator/v1/breakage/rejections`                       | `breakage.read`   | Refusal counts by day and reason.                                                                                                                                                                         |
| POST   | `/operator/v1/breakage/reporters/{reporter_hash}:revoke` | `breakage.revoke` | Revoke the installation behind a reporter hash of the current or previous epoch. Requires `X-AH-Reason`.                                                                                                  |

The detail view lists reporter hashes only for the current and previous
epoch, and only to a caller with `breakage.revoke`; that is the only way a
maintainer obtains a hash to revoke.

Triage answers: `200`/`201` on success; `401` for a missing or non-operator
credential (including an installation token and a tenant credential); `403
permission_denied` when the token lacks the permission (for example no
`mfa`); `404 group_not_found` or `reporter_not_found`; `409
invalid_transition` for a status change the [lifecycle](#lifecycle) does not
allow; `422` for an invalid body, including `reason_required` (revoke
without `X-AH-Reason`), `invalid_issue_url` and `invalid_version`
(`fixed_in_version` must match the `app_version` grammar).

The details, as implemented (BI3):

- **`401` reasons:** `operator_credential_missing` (no `Authorization:
Bearer`), `operator_credential_invalid` (a bad, expired or foreign-issuer
  token, a tenant-audience token, an installation token) and
  `tenant_credential_refused` (the tenant session cookie, even beside a valid
  operator token), each with `WWW-Authenticate: Bearer realm="operator"`.
  The credential is checked before anything else, so an unauthenticated
  request learns nothing about a group, a hash or a body.
- **Other `422` reasons:** `invalid_body` (a member missing, unknown, of the
  wrong type or outside its rules, with its `pointer`: `fixed_in_version`
  without `status: resolved`, `ignored_until` without `status: ignored` or not
  an RFC 3339 time in the future, a note of 0 or more than 4000 characters,
  only white space or with a control character other than a line break or
  tab, an empty patch), `invalid_reason` (`X-AH-Reason` repeated, not UTF-8,
  over 500 characters or with a control character), `invalid_query` (an
  unknown, repeated single-valued or invalid parameter) and `invalid_cursor`.
  `400 malformed_json`, `413 body_too_large` (16 KiB) and `415
unsupported_media_type` as on the ingest origin. No answer echoes a value.
- **The list:** `status` may repeat (any of them); the other filters are exact
  matches; `app_version` matches groups with that version in their daily
  breakdown; `seen_since` (RFC 3339) compares with the latest reported hour.
  Every sort is descending (`first_seen`: the newest breakages first), ties
  broken by the group id, also descending. `limit` is 1 to 100 (default 50).
  `next_cursor` is a keyset cursor (the last row's sort value and id), so a
  group created or re-counted between two pages neither repeats a row nor
  skips one; a cursor is bound to its sort.
- **`PATCH` semantics:** resolving sets `fixed_in_version` (or clears it),
  ignoring sets `ignored_until` (or clears it: never reopens by itself),
  reopening clears `fixed_in_version`, any other change clears
  `ignored_until`. `issue_url: null` clears the link. A request for exactly
  the state the group is already in is a `200` no-op that audits nothing,
  so a retried request is harmless; any other change to the current status
  is `409`. `X-AH-Reason` is optional here and on notes (recorded when
  given), required on a revocation.
- **Revocation:** `POST …/reporters/{reporter_hash}:revoke` takes the hash as
  32 lower-case hex digits and an optional body `{ "cause": "abuse" |
"operator_request" }` (default `abuse`, the installation row's
  `revoke_reason`); the free-text justification is `X-AH-Reason`, stored in
  the audit row. It answers `200 { "revoked": true }`, also when the
  installation was already revoked.
- **The detail** carries at most 1000 rows each of the daily breakdown (the
  latest days), notes and status changes (the latest, shown oldest first)
  and reporters.
- **`Idempotency-Key`.** Every write (`PATCH` and its `POST` fallback, a
  note, a revocation) accepts it, optionally (no triage write moves money),
  following Platform-API.md § Idempotency keys and the record of
  Enterprise-Control-Plane.md §1.7: the key is 1 to 255 visible ASCII
  characters, given once (otherwise `422 invalid_idempotency_key`), scoped to
  the operator (`sub`), the operation (`PATCH` for a group change by either
  method) and the canonical path. The first successful write records, in its
  own transaction, SHA-256 of the canonical body (the typed request
  re-serialized, so member order and white space do not matter; a
  revocation's defaulted cause counts as given) and of `X-AH-Reason`, and
  its response. A retry with the same key and payload within 24 hours
  replays that status and body and writes nothing (no second note, no
  second audit row; a replayed group change answers the group as it was
  then, even if it has moved since); the same key with another body or
  reason is `409 idempotency_key_reused_with_different_payload`; after 24
  hours the key starts a new write. Refusals are not recorded. The record is
  written in the write's own transaction rather than as the platform's
  committed `in_progress` claim: each triage write is one short transaction,
  and a concurrent retry with the same key waits at its record insert for
  the first to commit, then rolls its own write back and replays, so no
  claim lease or reclaim is needed. The key is never logged or echoed; the
  request log's outcome of a replay is `replayed`.

Authentication is the platform's operator credential: an
`Authorization: Bearer` token whose audience is `ah_auth::OPERATOR_AUDIENCE`,
validated with `ah_auth::validate_operator_token`, with a tenant session
cookie refused outright. `admin_handlers::require_operator` in
`ah-platform-api` implements exactly this boundary, but it takes a
`PlatformApiState`, and `ah-breakage-ingest` must not depend on
`ah-platform-api`. BI3
moves the boundary check into `ah-auth` (`ah_auth::operator::require_operator_bearer`)
and makes `require_operator` call it, so both planes share one
implementation.

Operator tokens are HS256 JWTs signed with the **platform's** JWT secret
(`ah_auth::operator_jwt_config` derives the operator configuration from the
base platform configuration), and the same secret signs tenant tokens. So
whatever validates operator tokens can also mint tenant tokens for the whole
platform. Only the triage process holds that secret; the public ingest
process never does (see [Running the service](#running-the-service)).

Permissions:

- The PRD's roles are not in code yet (`OperatorClaims` carries `sub`,
  `email`, `aud`, `iss`, `mfa` and no role). Until they are, any valid
  operator token grants `breakage.read`, and `breakage.triage` and
  `breakage.revoke` require `mfa = true` (`Permission::granted_by`, the one
  place the mapping will change).
- When the roles land, the mapping proposed for the PRD's role table is:
  `breakage.read` for every operator role; `breakage.triage` for
  `sre_operator` and `op_admin`; `breakage.revoke` as a JIT scope with a
  reason, like the PRD's other write scopes. Breakage data holds no customer
  data, so reads need no elevation and no lockbox.

Every mutation, and every revocation, is audited as an operator action, in
the shape of the platform's `admin_audit_log` (operator id, action, target,
reason, JSON detail, creation time; append-only by trigger). The table lives
in this service's own database, `breakage_audit_log`, with the same columns
and the same immutability trigger, `INSERT` and `SELECT` granted to
`breakage_triage` only. Writing the platform's table instead would need a
login into the tenant database from this service, which its separate
database exists to avoid. The `action` values are `breakage_status_change`,
`breakage_note`, `breakage_issue_link` and `breakage_revoke`. The detail
holds the group id and the old and new status, never note text. When the
PRD's WORM audit store lands, these rows are shipped there with the rest.

### Triage CLI

There is no platform admin CLI, and the `ah` CLI has no operator commands
(the operator plane is unavailable in local mode, Operator-Console-PRD.md §1).
So the triage CLI is a second binary of the platform crate,
`ah-breakage-triage`, an HTTP client of the routes above. It reads the
operator token from a file named by `--token-file` or, without one, from
`AH_OPERATOR_TOKEN`, never from a flag value. It sends the token only to the
configured origin (`--endpoint` or `AH_BREAKAGE_TRIAGE_ENDPOINT`), which must
be `https` unless it is a loopback address, and follows no redirect. Its
logic is the library module `triage_cli` (`run` over injected standard input
and output, returning errors), so the binary only parses arguments. As
implemented, the filter and value options belong to their commands (`list
--status …`, `resolve <id> --fixed-in …`, `ignore <id> --until …`), `list`
takes every REST filter, follows `next_cursor` up to `--limit` groups
(default 100), and a global `--reason` sends `X-AH-Reason` with a change.

```
ah-breakage-triage <COMMAND>

DESCRIPTION: Triage breakage groups reported by Agent Harbor installations

COMMANDS:
  list                        List groups (filters as the REST list)
  show <GROUP_ID>             Show one group with its breakdown and notes
  ack <GROUP_ID>              Mark acknowledged
  resolve <GROUP_ID>          Mark resolved
  ignore <GROUP_ID>           Mark ignored
  reopen <GROUP_ID>           Mark open
  link <GROUP_ID> <URL>       Set the issue URL
  note <GROUP_ID>             Add a note (text from --message or stdin)
  rejections                  Show refusal counts by reason

OPTIONS:
  --endpoint <url>            The triage origin
  --token-file <path>         A file holding the operator token
  --fixed-in <version>        With resolve: the first version carrying the fix
  --until <date>              With ignore: when the group may reopen
  --status <status>           With list: filter (repeatable)
  --subsystem <id>            With list: filter
  --provider <id>             With list: filter
  --json                      Machine-readable output
```

### WebUI page

A Breakage page in the admin plane UI (the M12 seed that the PRD's operator
console expands): `platform/src/admin/BreakageGroupsPage.tsx` and
`BreakageGroupDetailPage.tsx`, view models in
`platform/src/viewmodel/admin-breakage-vm.ts`, the `AdminApi` seam extended in
`platform/src/admin/types.ts`, and routes `/breakage` and `/breakage/:groupId`
in `webui/admin/src/AdminApp.tsx`. It shows the list with filters and sorting,
a group's fields, counts, distinct reporters, a per-version chart of daily
occurrences, the notes and the status controls.

The admin UI's client (`webui/admin/src/adminApiClient.ts`) calls one origin
with the operator bearer token. The deployment therefore routes
`/operator/v1/breakage/*` on the admin origin to the triage process (a path
rule on the front proxy), rather than the UI calling a second origin, which
would need CORS on the triage listener.

As implemented (BI6):

- **The seam.** The pages take a `BreakageTriageApi`, a slice declared beside
  `AdminApi` in `platform/src/admin/types.ts` (`listBreakageGroups`,
  `getBreakageGroup`, `updateBreakageGroup`, `addBreakageNote`,
  `breakageOperatorCapabilities`), and `AdminPlaneApi` is the union the admin
  artifact's client satisfies. `AdminApi` itself is unchanged, so the tenant
  tree's `/admin/*` shells, which inject the tenant `apiClient`, keep
  compiling. The wire types (`BreakageGroupSummary`, `BreakageGroupDetail`,
  `BreakageGroupQuery`, `BreakageGroupPatch`, …) are in
  `js-libs/rest-client/src/types.ts`, beside the M12 admin types, mirroring
  `triage/model.rs` member for member; the open-source stub
  (`js-libs/platform-contract/src/admin/index.tsx`) mirrors the slice and
  exports the two pages as "available on Agent Harbor Cloud" notices, so the
  admin artifact still builds without the submodule.
- **Routes.** `webui/admin/src/AdminApp.tsx` mounts `/breakage` and
  `/breakage/:groupId` under `Router base="/admin"`. The pages' links are
  relative to the router base (`basePath`, default `/breakage`).
- **The list.** A status checkbox per status (any of them), exact-match text
  filters for subsystem, provider, collection path, surface, error class and
  version, a "seen since" UTC day, the four descending sorts, and a "Load
  more" button that follows `next_cursor` (25 groups a page; the pager drops
  an id it already holds and discards an answer to a superseded query).
- **The detail.** The closed-vocabulary fields, the changed fields, the
  counts (occurrences as "at least N", reports, distinct and established
  reporters), a per-version chart of daily occurrences (the breakdown summed
  per day and version, every day between the first and the last shown), the
  notes, the status history, and the reporter hashes when the service sends
  them (only with `breakage.revoke`). The controls are exactly the
  maintainer edges of the lifecycle: acknowledge, resolve (with an optional
  fixed-in version, checked against the `app_version` grammar), ignore (with
  an optional UTC day, which must be in the future) and reopen. Each write
  sends an `Idempotency-Key` (a UUID), kept until the change succeeds, so
  resubmitting a change whose answer was lost replays it.
- **Permissions in the UI.** The client decodes (does not verify) the
  operator token's payload, and the controls follow `Permission::granted_by`:
  without `mfa = true` they are disabled with the reason ("Changing a group
  needs the breakage.triage permission, which requires an operator token
  issued after multi-factor authentication …"). A `403` from the service
  disables them with the same reason, whatever the token said: the service
  stays the only authority.
- **Rendering.** Every server value is rendered as a text node or an
  attribute value; no markup is built from data. The only link built from a
  group is its issue link, rendered only when it passes the service's own
  rule (`https://`, no query or fragment, visible ASCII) and opened with
  `noopener noreferrer`. The client sends no cookie (`credentials: 'omit'`),
  never caches (`cache: 'no-store'`), follows no redirect, and its errors
  name only the status and the problem's reason.
- **Not in BI6.** Editing the issue link, the revoke action and the
  rejections view have REST and CLI routes but no page yet.
- **Development and tests.** `webui/admin/vite.config.ts` reproduces the
  path rule on its dev and preview servers when `BREAKAGE_TRIAGE_SERVER_URL`
  names the triage process. `webui/e2e-tests/start-servers.sh`, when the
  platform submodule is present, re-runs itself inside
  `scripts/with-ephemeral-postgres.sh`, migrates the database, starts
  `serve-ingest` (with the JWT secret and the triage login removed from its
  environment) and `serve-triage` (with a JWT secret generated for the run
  and handed to the Playwright process alone, never exported to the other
  servers the harness starts),
  seeds three groups through the ingest routes
  (`webui/e2e-tests/seed-breakage-ingest.mjs`: three registered
  installations, seven reports), and serves the admin artifact on its own
  loopback origin with the path rule (a RegExp key, `^/operator/v1/breakage/`,
  so nothing outside the prefix is forwarded). `just webui-build-mock` builds
  `ah-breakage-ingest`.

### Running the service

The binary `ah-breakage-ingest` has two subcommands, `serve-ingest` and
`serve-triage`, run as **separate processes**:

- `serve-ingest` serves the public ingest router with the `breakage_ingest`
  login. It has no JWT secret and no triage login in its environment.
- `serve-triage` serves the triage router and `/metrics` with the
  `breakage_triage` login and the platform JWT secret, on an internal origin
  only.

As implemented (BI3): `serve-triage` listens on `BREAKAGE_TRIAGE_LISTEN`
(default `127.0.0.1:8091`), connects with the URL in
`BREAKAGE_TRIAGE_DATABASE_URL`, and validates operator tokens under
`AH_JWT_SECRET` (at least 32 bytes) and `AH_JWT_ISSUER` (required), the
variables `ah-platform-access-point` reads; it refuses to start without them.
`serve-ingest` refuses to start when `AH_JWT_SECRET` or
`BREAKAGE_TRIAGE_DATABASE_URL` is set at all, naming the variable and never
its value. `GET /metrics` (BI4) is the one triage route that takes no
operator credential, so a scraper needs no short-lived operator token; it
serves counts under closed-vocabulary labels only. That is sound only
because the triage listener is internal: it binds loopback by default, and
a deployment that binds it elsewhere must keep it off every public network
(an unauthenticated scrape also costs a read of the counters table and a
count of the groups). A deployment that mounts the exported triage router on
a reachable origin (below) must not expose `/metrics` there: it routes that
path to an internal-only listener or blocks it at the proxy.
`openapi --triage` prints the triage origin's document.

One process with two listeners would put the platform's token-signing secret
in the address space of a public, unauthenticated endpoint. Both routers are
also exported, so a later deployment can mount the triage router elsewhere
(for example on the operator console's origin). The retention job is a third
subcommand, `retention`, run hourly by the deployment's scheduler with the
maintenance login (BI4: URL in `BREAKAGE_RETENTION_DATABASE_URL`, batch
size `BREAKAGE_RETENTION_BATCH_SIZE`, default 1000; one run, then exit; a
run that finds another holding the lock exits successfully having done
nothing). Two more subcommands exist since BI2: `migrate` applies the pending
migrations with the migration login, and `openapi` prints the ingest
origin's OpenAPI document.

### Deployment

As implemented (BI7): the NixOS module
`nix/nixos-modules/ah-breakage-ingest.nix`
(`services.agent-harbor.breakage-ingest`, exported as
`nixosModules.ah-breakage-ingest` and imported by `nixosModules.default`),
the same pattern as the access point and the admin API, deploys the service
on one host:

- four systemd units, each as its own system user: `agent-harbor-breakage-migrate`
  (`migrate`, a oneshot ordered before the rest), `agent-harbor-breakage-ingest`
  (`serve-ingest`, on loopback behind the front proxy), `agent-harbor-breakage-triage`
  (`serve-triage`, on loopback or an internal address; an unspecified
  address is refused at evaluation) and `agent-harbor-breakage-retention`
  (`retention`, run by an hourly timer with `Persistent = true`). The
  ingest unit's environment holds no JWT secret, no triage login and no
  secrets file of another unit; only the triage unit reads the platform
  JWT secret, from its own EnvironmentFile outside the Nix store;
- the database (`database.createLocally`, the default): a dedicated
  database on the host's PostgreSQL owned by the migration login
  (`breakage_migrator`, `CREATEROLE`, not a superuser), `CONNECT` revoked
  from `PUBLIC`, the maintenance login (`breakage_retention`, a member of
  `breakage_owner`) created after the migrations, and all four logins
  authenticated by peer credentials over the UNIX socket, each system user
  mapped to exactly one role in `pg_ident.conf`. No database password
  exists. With a managed PostgreSQL each unit reads its URL from its own
  EnvironmentFile instead;
- the public ingest origin (`frontProxy.ingest`, nginx): the HTTPS vhost
  (`onlySSL`) has exact locations for the three ingest routes and `404` for
  everything else (no triage route, no `/metrics`), `X-Forwarded-For`
  replaced by the peer address, `trusted-proxies` the loopback addresses,
  and an access log whose format records time, method, path without the
  query string, status, sizes and duration: no client address, no
  forwarded-for header, no other header. nginx's error log has no format
  and every request-level message carries `client: <address>`, so the
  origin's error log records only `emerg`. Plain HTTP for the same name is
  a second vhost with the same logging that serves only the ACME HTTP-01
  challenge and a redirect to HTTPS. It is not `forceSSL`, because nixpkgs
  renders that redirect as a `server` block without the vhost's
  `extraConfig`, which nginx's default `combined` access log (client
  address, request line with the query string) would then cover. Without a
  front proxy `trusted-proxies` is left unset rather than empty, which
  `serve-ingest` refuses;
- the internal operator origin (`frontProxy.triage`): bound only to the
  listed internal addresses, `allow` for the operator networks and
  `deny all`, `/operator/v1/breakage/` to the triage listener, and `404` for
  `/metrics` and everything else; a local scraper reads `/metrics` from the
  loopback listener.

`nix/nixos-modules/tests/ah-breakage-ingest-eval-test.nix` checks all of
this at evaluation time. The module has no option for the `ingest_paused`
switch of [Responses](#responses): the binary offers no way to throw it on a
running service (it is an in-process flag only tests set), recorded as
platform issue
`issues/2026-10-24-the-breakage-ingest-pause-switch-cannot-be-thrown-in-production.md`. The module names no host: the ingest origin's name
is [Open Question 1](#open-questions), and the default endpoint compiled
into release builds (`ah_config_types::breakage_reports::DEFAULT_ENDPOINT`)
stays `None` until it is decided, so a release build sends nothing until
the operator configures an endpoint. No build-time mechanism sets it: the
spec does not say how a release build would name the origin, and a value
injected by the build environment would be a second, unreviewed way to move
the endpoint, which the policy floor exists to prevent. There is no
`pkgs.ah-breakage-ingest` yet, for the reason recorded at
`ah-admin-api-binary` in `nix/packages.nix` (the crate's registry
dependencies are in the platform lock, and `inputs.platform` follows the
platform's `dev`); a deployment passes the binary it built from the
platform workspace as `package`.

## Retention and deletion

Serves: BI-AREQ9, BI-AREQ7.

| Data                                  | Kept                                                                               |
| ------------------------------------- | ---------------------------------------------------------------------------------- |
| `breakage_reports` (accepted reports) | 30 days after `received_on`                                                        |
| `breakage_group_reporters`            | until the epoch's key is destroyed: at most 60 days                                |
| `breakage_reporter_epochs.hmac_key`   | set to NULL 30 days after the epoch ends                                           |
| `breakage_group_daily`                | 400 days                                                                           |
| `breakage_groups` and their notes     | 400 days after `last_seen_at`, in any status                                       |
| `breakage_rejections_daily`           | 400 days                                                                           |
| `breakage_installations`              | until opt-out (deleted at once), or 180 days after the last report or registration |
| `breakage_audit_log`                  | the platform audit policy (append-only; shipped to the WORM store when it lands)   |
| Client local log                      | capped at 1 MiB, deleted by `ah breakage-reports disable` unless `--keep-log`      |

A retention job in `ah-breakage-ingest` runs hourly, deletes in bounded
batches, and is idempotent. It takes an injected clock, so its tests advance
time rather than wait.

As implemented (BI4): "kept N days after `d`" means deleted by the first
run on day `d + N` or later. When an epoch's key is destroyed the job also
deletes that epoch's remaining raw reports (received at most 7 days after
the epoch ended, so the 30-day rule alone would keep them up to 7 days past
the key), which keeps the 60-day bound on linking two reports for raw reports too.
Expired `breakage_request_idempotency` records (24 hours, BI3) are deleted
at `expires_at`. An idle installation that the maintainers had revoked is
counted with cause `revoked`, every other idle one with `idle`. A run holds
a session advisory lock, so two replicas never sweep at once; every
statement is also correct without it.

**Opt-out** deletes the installation row immediately. Its past reporter
hashes stay until their epoch key is destroyed, but without the installation
id they cannot be linked to anything: the id existed only in that row and in
the client's credential file, which `disable` also deletes. Its past reports
stay in the group counts, which hold no personal data; opting out stops
future reports and removes the credential, it does not rewrite the counts.
If the service cannot be reached, `disable` still deletes the local
credential and sets `enabled = false`, says that the service-side row was
not deleted, and the row is then removed by the 180-day idle rule.

## Observability

Serves: BI-AREQ1, BI-AREQ8.

The triage listener serves `GET /metrics` (Prometheus text exposition) with
counters and gauges that carry no content. Labels are limited to closed
vocabularies (registry ids, reason codes, statuses, routes), so no label can
carry client text:

- `breakage_ingest_requests_total{route, status}`
- `breakage_ingest_rejections_total{reason}`
- `breakage_ingest_dispositions_total{disposition}` (accepted, duplicate)
- `breakage_reports_accepted_total{subsystem, provider, collection_path}`
- `breakage_groups_total{status}` (gauge)
- `breakage_groups_created_total`, `breakage_groups_regressed_total`
- `breakage_installations_registered_total`,
  `breakage_installations_deleted_total{cause}` (opt_out, idle, revoked)
- `breakage_rate_limited_total{limit}`
- `breakage_ingest_request_duration_seconds` (histogram)
- `breakage_retention_deleted_rows_total{table}`

As implemented (BI4): the ingest and triage processes are separate and
ingest may run as several replicas, so the counters live in the database
table `breakage_metric_counters` (sample, label set, value). Each ingest
replica accumulates its increments in memory and adds them every 15
seconds and at shutdown; the retention job adds its counts in the
transaction that deleted the rows; `breakage_groups_total` is counted at
scrape time. Labels are built only from `&'static str` values (route
templates, never paths; the registry's own ids, never the report's
strings), and the table's `CHECK` limits label values to
`[A-Za-z0-9_.:/+-]`. `breakage_rate_limited_total{limit}` uses
`ip_requests`, `ip_registrations`, `installation_reports` and
`installation_new_groups`.

The service logs request ids, routes, statuses, latencies and dispositions.
It never logs a body, a request header (so never a token), an IP, a reporter
hash or a refused value: the request log is the service's own middleware,
which records the matched route template rather than the URI and no header
at all (no generic HTTP tracing layer is used), and the privacy tests scan
the captured log for the fixture markers and for the test installation's
token, its secret and its id.

## Threat model

Serves: BI-AREQ2, BI-AREQ7, BI-AREQ8.

| Threat                                                                | Mitigation                                                                                                                                                                                                                                                    |
| --------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| An honest client leaks a secret or PII through an allowed field       | Closed schema, closed registry vocabulary, path grammar, detectors DS1-DS8 on both sides, reject-whole, corpus tests.                                                                                                                                         |
| A field name that is itself sensitive (an account id used as a key)   | Dynamic map positions collapse to `*` client-side; DS1-DS6 refuse id-like and host-like segments; passive paths name only expected members.                                                                                                                   |
| Spam: floods of reports                                               | Per-IP limits, per-installation hourly and daily limits (duplicates count too), body size limit, one counted report per (installation, group, hour).                                                                                                          |
| Poisoning: fabricated breakage that looks widespread                  | Registration limited per IP; `distinct_established_reporters` counts only installations at least 72 h old; new-group cap per installation; maintainers revoke abusive reporters. A determined Sybil attacker with many IPs remains possible (Open Questions). |
| Poisoning: hiding a real breakage                                     | An attacker cannot affect another installation's reports: the natural key that makes a report a `duplicate` includes the installation.                                                                                                                        |
| Enumeration                                                           | No read route on the ingest origin; registry-closed values; the triage origin requires an operator token.                                                                                                                                                     |
| Replay                                                                | Natural-key idempotency per installation; `window_start` must be within 7 days; a replayed report is `duplicate` and changes no count; a raise only ever increases it.                                                                                        |
| Token theft from the client                                           | The token can only submit reports and delete its installation; it is stored `0600`, sent only to the configured endpoint, and the endpoint is a security-critical key that a repository cannot redirect.                                                      |
| A malicious repository turns reporting on                             | `enabled` is a security-critical key: an untrusted scope may only turn it off; consent requires a receipt only `enable` writes.                                                                                                                               |
| Covert channel by a malicious client                                  | Out of scope: a malicious client already holds the data. The allow-list bounds what an honest but buggy client can leak; there is no report id, and the service derives the fingerprint itself rather than accepting opaque bytes.                            |
| An agent fabricates events under the operator's installation          | The daemon's outbox route refuses session capability tokens; only the GUI token and validated REST credentials of AH components are accepted.                                                                                                                 |
| Compromise of the public ingest process leaks the platform JWT secret | The ingest process never holds it: only the separate triage process validates operator tokens.                                                                                                                                                                |
| Linking reports to a person                                           | No account, email or IP stored; random installation id unrelated to `ah-device-id`; rotating reporter hashes with destroyed keys; dates rather than times on installation rows.                                                                               |
| Compromise of the public ingest endpoint                              | Separate process, database and logins; the ingest login cannot read notes or write statuses, and the service has no login into the tenant database at all.                                                                                                    |

## Account limits handoff

Serves: BI-AREQ1, BI-AREQ6.

The account limits campaign owns wiring its collectors to this contract
(the "opt-in breakage telemetry" backlog entry in
[Account-Limits-Dashboard.md](Account-Limits-Dashboard.md#planned-changes),
milestone AL22 of its plan).
This section is the contract it implements against.

- **Registry entry** (BI1, in `ah-breakage-report`). `account-limits` with
  the providers of `LimitProvider` that have a limit source
  (`LimitProvider::has_limit_source`), the collection paths
  `proxy_header`, `proxy_body`, `provider_api`, `browser_page` and
  `agent_output` (the `LimitSource` spellings; `legacy_accounts_toml` and
  `credential_metadata` are not collection paths), and the surfaces
  `anthropic.oauth_usage`, `openai_chatgpt.wham_usage` and
  `google_code_assist.retrieve_user_quota` (`UsageEndpoint::surface`), each
  registered for `proxy_body` and `provider_api` with variant `v1`. Header,
  browser and agent-output surfaces are added by the milestones that create
  them (AL13 names the browser surfaces, AL19 the agent-output patterns), in
  the same change as their collectors, server first.
- **Detail on drift** (AL22). `CollectError::Drift { surface }` and
  `UsageBodyError::Drift { surface }` carry no detail today
  (`crates/ah-account-limits/src/collector.rs`, `src/bodies.rs`). AL22 adds
  a typed `DriftDetail { error_class, variant, changed_fields }` built by
  the parser at the point it fails (the parser knows the member and the type
  it wanted), never from the body after the fact, and with
  `ah-breakage-report`'s default features as a dependency of
  `ah-account-limits`. The other `Drift` sources in
  `crates/ah-account-limits/src/api_collectors.rs` map to their own classes:
  a 3xx to `unexpected_redirect`, a body over `MAX_USAGE_BODY_BYTES` to
  `body_too_large`.
- **Status detail** (AL22). The HTTP classes need the status, which the
  collector errors drop today: `api_collectors.rs` maps 401 and 403 to
  `CollectError::Invalid`, 5xx to `Transport { code: "status_5xx" }`, and
  every other non-2xx, non-3xx status (404 and 410 included) to
  `Transport { code: "status_other" }`. AL22 keeps the status class
  alongside these errors (a typed field, not a string) so the scheduler can
  apply the rules below.
- **The browser runtime's details.** `usageError` in
  `crates/ah-cli/src/browser_usage_runtime.js` attaches `details` that hold
  page values (`{ used }`, `{ seconds }`, `{ limit }`). These must never reach
  a report. The browser collector maps a `USAGE_DOM_DRIFT` error to a logical
  field name and an error class only.
- **What is reported.**
  - Every `Drift` outcome, on every collection path, as one event.
  - HTTP classes only when persistent: `http_404` and `http_410` on the first
    occurrence; `http_401` and `http_403` only on a provider API collection
    whose credential is not expired and whose proxy traffic for the same
    account succeeded within the last hour; `http_429` only after three
    consecutive throttles that each outlasted `Retry-After`; `http_5xx` only
    after the 6-hour backoff cap (`BACKOFF_CAP_MS`) has been reached.
  - `SignedOut`, `Invalid` (other than above), `Unsupported`,
    `CredentialExpiredAwaitingAgentRefresh` and the transport failures that
    carry no status (`connect`, `timeout`, `body`) are never reported: they
    describe the operator's account or network, not the provider's surface.
- **Where.** The scheduler (`ah_rest_server::account_limits::scheduler`, at
  the point it records `CollectorOutcome::Drift`) submits to the daemon
  outbox in process. The proxy recorder (`record_usage_body` in
  `crates/llm-api-proxy/src/account_limits.rs`) and the browser collector
  submit over the daemon's local route.
- **Manual drift recording ends.** Once this wiring lands, the AL milestones'
  manual step "Record any parser drift as an issue …" is needed only on
  installations that have not opted in.

## Tests and fixtures

- **Real database.** Every storage, grouping, regression, retention and
  triage test runs against a real Postgres started by
  `scripts/with-ephemeral-postgres.sh` (through `just test-platform` or
  `just test-rust-package ah-breakage-ingest`); the platform's `*_pg` tests
  skip without `DATABASE_URL`, so the milestones name the recipe, not a bare
  `cargo test`.
- **Real HTTP.** Ingest and triage tests start the real routers on a loopback
  listener and use a real HTTP client. The platform-side end-to-end test
  (BI7) runs the `ah-breakage-report` client runtime (a parent crate, so the
  dependency direction is allowed) against the real ingest service.
- **Justified fakes.** The `agent-harbor`-side client tests cannot start the
  platform service (the dependency direction forbids it), so they run against
  a small loopback fixture server that applies the real shared validator and
  scripts the statuses the client must handle (`429` + `Retry-After`, `401
installation_unknown`, `403 installation_revoked`, `503`). Each test file's
  header comment states this, as the Mocking Policy
  (`metacraft-dev-guidelines` repository,
  `policies/documentation-conventions.md` § "Mocking Policy in Integration
  Tests") requires.
- **Time.** Rate limits, hour windows, epochs, retention and the regression
  grace use an injected clock (`ManualClock` for the per-IP limiter, a clock
  trait elsewhere).
- **Invented fixtures only.** Versions like `0.7.3`, `example.com`, invented
  surfaces under `breakage-selftest`, synthetic secrets generated in the test
  in the detector's documented shapes. Every privacy test scans its captured
  logs and the database dump for the seeded markers and reports a count.

## Implementation

The report contract (BI1) is in `crates/ah-breakage-report`, a workspace
member and workspace dependency:

- `src/schema.rs`: `BreakageReportV1`, `ChangedField`, `ClientInfo` and the
  closed enums `ErrorClass`, `Expected`, `Observed`, `Component`, `OsFamily`,
  all `deny_unknown_fields`, `utoipa::ToSchema` behind the `utoipa` feature.
  Each enum's wire spellings are written once and shared by serde,
  `as_str` and `ALL`.
- `src/registry.rs`: `SubsystemSpec`, `SurfaceSpec`, the `account-limits`
  entry of [Account limits handoff](#account-limits-handoff),
  `breakage-selftest` behind `cfg(any(test, feature = "test-registry"))`,
  `PRODUCTION_SUBSYSTEMS`, the lookups that close the
  `(subsystem, provider, collection_path, surface, variant)` tuple, and the
  id grammars.
- `src/field_path.rs`: the [field path](#field-paths) grammar.
- `src/detectors.rs`: DS1-DS8 as pure functions over a segment
  (`scan_segment`) and a whole path (`scan_path`).
- `src/validate.rs`: `validate_report`, `validate_report_at`, `Rejection`
  (reason and RFC 6901 pointer only) and `ValidatedReport` (private fields,
  no public constructor).

BI1b adds, in the same crate:

- `src/path.rs`: `FieldPath` (`root`, `push_key`, `push_dynamic`,
  `push_array`; no constructor from a string) with the
  [collapsing rules](#field-paths).
- `src/builder.rs`: `BreakageEvent` (private fields), `BreakageEventBuilder`,
  `FieldChange`, `BuildError`; see [Builder](#builder).
- `src/fingerprint.rs`: `shape_fingerprint`, `group_key` (over a
  `ValidatedReport`) and `event_shape_fingerprint`, `event_group_key` (over a
  built event).
- `src/aggregate.rs`: `HourlyAggregator`, the `Clock` trait and
  `SystemClock`, `ReportingClient` (grammar-checked client fields),
  `round_occurrences`, `format_window_start`; see [Aggregation](#aggregation).

Features: `default` (pure), `utoipa`, `test-registry`, and `client` (BI5,
below).

The ingest service (BI2) is `platform/crates/ah-breakage-ingest`, a member of
the platform workspace, with `ah-breakage-report` (feature `utoipa`) and
`ah-db-migrations` as path dependencies on this repository. Its integration
tests enable `test-registry` as a dev-dependency feature, which Cargo's
resolver applies to test builds only, so the production binary refuses
`breakage-selftest`.

- `src/ingest.rs`: `ingest_router(state)` (the three routes of
  [Endpoints](#endpoints), a Problem+JSON 404 fallback) and `IngestState`
  (the store, an injected `ah_breakage_report::Clock`, and the
  `ingest_paused` switch, `set_paused`; since BI2b also the `IpLimiter`,
  `with_ip_limiter`). A report is checked in this order: the per-IP
  request limit (`429`, BI2b), the pause switch (`503`), the media type (`415`; `application/json` with
  any parameters), the body size while it is read (`413`; up front from
  `Content-Length`, while streaming otherwise), the validator over the bytes
  (`400`, `422`), the installation token (`401`, `403`), the accept
  transaction with the per-installation limits (`202`, `429`). Validation precedes authentication: a refusal depends
  on the bytes alone and costs no credential lookup, and the validator is
  the same open code the client runs. Reviewed for BI2: this lets a client
  without a token learn the validator's verdict on any bytes, which the
  open-source validator already gives anyone offline, so it is no oracle;
  and it lets such a client add one to a refusal counter per request, which
  registration (free, unauthenticated) would allow anyway. Both are bounded
  by BI2b's pre-authentication per-IP limit, which sits in front of every
  check. Every refusal of a report, `413` and
  `400` included, increments `breakage_rejections_daily` for its reason; a
  failure to count is logged without content and does not change the
  answer. Refusals of the registration body use the validator's reasons
  (`malformed_json`, `unknown_field` at `""`, `missing_field`,
  `invalid_type` and `schema_version_unsupported` at `/schema_version`) and
  are not counted, since the counters are about reports.
- `src/problem.rs`: `Problem` (`type`, `title`, `status`, `detail`,
  `request_id`, and `pointer` on `422` only) and `IngestError`, with fixed
  titles and details per reason; a `401` carries
  `WWW-Authenticate: Bearer realm="breakage-reports"` (RFC 6750 §3) and a
  `503` `Retry-After: 300`.
- `src/token.rs`: `InstallationToken` (`ahbr1.<id>.<secret>`: 32
  lower-case hex digits and 43 base64url characters, parsed strictly: one
  spelling per token), `InstallationId`
  (128 bits from the OS RNG, stored as a `uuid` without version bits) and
  `InstallationSecret` (256 bits; the stored value is `SHA-256` of its 32
  bytes, compared with `subtle` in constant time). None of them prints its
  value through `Debug`.
- `src/store.rs`: `BreakageStore` over a pool of the `breakage_ingest`
  login. `register`, `authenticate` (an `AuthenticatedInstallation` with
  private fields; a revoked installation is reported only after its secret
  matched), `delete_installation` (idempotent; the secret must match; a
  revoked installation may delete itself), `count_rejection` and `accept`,
  which takes only a `ValidatedReport` and runs the transaction of
  [Grouping and aggregation](#grouping-and-aggregation). Its details:
  - the request counters update first and lock the installation row; they
    re-check that the installation still exists and is not revoked;
  - reporter epoch `n` covers `[n, n + 1) × 30 days` from the Unix epoch;
    the epoch containing `window_start` is created on demand with a random
    key (`INSERT … ON CONFLICT DO NOTHING`, then read, so concurrent
    creators agree);
  - the reporter hash is `HMAC-SHA-256(epoch key, installation id bytes)`
    truncated to 16 bytes;
  - `breakage_group_daily.day` and `breakage_group_reporters.first_seen_on`
    are the date of `window_start`; `breakage_reports.received_on`, the
    installation's dates and the counters' hour are the service clock's;
  - **established** is `received day - registered_on >= 4`: the row holds a
    date, so a registration happened at the latest just before the midnight
    ending `registered_on`, and 72 hours later is the midnight starting
    day 4. This never counts a younger installation as established, at the
    cost of up to a day's delay;
  - `accept` returns `InstallationUsage` (reports this hour and day,
    duplicates included, and new groups today), the value BI2b's
    per-installation limits compare against; the regression rule's place
    (BI4) is marked in the transaction.
    `StoreError` displays only an error's kind, SQLSTATE and constraint, never
    a server message (which can quote a value).
- `src/request_log.rs`: the request id (a random UUID, also in
  `x-request-id`; a client's id is never taken) and the one log line per
  request: id, method (an extension method is logged as `other`), the
  matched route template (`unmatched` otherwise, never the URI), status,
  latency and outcome (a disposition or a reason code). No header, address,
  query, body or pointer. It replaces a generic HTTP tracing layer.
- `src/db.rs`: the embedded migration set (`POSTGRES_MIGRATOR`, tracking
  table `ah_schema_migrations`), `migrate(url)` under SQLx's migration
  advisory lock, and `connect_pool` (lazy, bounded acquire timeout).
- `migrations/postgres/20261023000001_genesis.{up,down}.sql`: the schema of
  [Schema sketch](#schema-sketch) with added `CHECK`s (whole hours on
  stored hours, non-negative counts, the key/destruction pairing of
  epochs), `breakage_audit_log` with its immutability trigger, and
  `breakage_revoke_reporter(bytea, text)` (`SECURITY DEFINER`, owned by
  `breakage_owner`, `EXECUTE` for `breakage_triage` only), whose body raises
  `feature_not_supported` until BI3 replaces it with a new migration
  (`20261023000002_triage_plane`, below), which also replaces this file's
  `issue_url` `CHECK`. The migration creates the three roles when missing (tolerating their
  concurrent creation by another database on the cluster; the two logins
  without a password, which the deployment sets), hands every object to
  `breakage_owner`, revokes `PUBLIC` and grants exactly
  [Database and roles](#database-and-roles), plus `SELECT, INSERT` on
  `breakage_audit_log` for `breakage_triage` (BI3 writes its audit rows; no
  role may update or delete them). It therefore runs as a superuser or as a
  migration login that owns the database and holds `CREATEROLE` (or is
  already a member of `breakage_owner` when an administrator created the
  roles): since PostgreSQL 16 a role's creator holds only the `ADMIN` option
  on it, so a non-superuser migrator grants itself membership in
  `breakage_owner` before handing it the objects. A login with neither is
  refused before any table exists (`test_bi2_migrates_as_a_createrole_database_owner_pg`).
  `breakage_owner` itself is `NOLOGIN`: it owns, it does not connect. The
  down migration leaves the cluster-wide roles in place.
- `src/limits.rs` (BI2b): the limit values of
  [Rate limits and suppression](#rate-limits-and-suppression), `IpLimiter`
  and `ClientKey`. `IpLimiter` holds a 256-bit key from the OS RNG, drawn
  when it is built and never persisted or exposed, and two
  `ah_auth::KeyedRateLimiter<ClientKey>` logs behind one mutex (a poisoned
  lock fails the request closed): every request (60 per minute) and
  accepted registration bodies (3 per hour and 10 per day, checked together
  so a request refused by one is recorded by neither). A sweep at most a
  minute apart drops each log's entries older than its own longest window,
  and each log holds at most `MAX_TRACKED_KEYS` (200,000) clients, a new
  client of a full log answering `429` until the next sweep.
  `ClientKey` is `HMAC-SHA-256(key, client octets)`: the IPv4 address
  (IPv4-mapped IPv6 included) or the IPv6 `/64` prefix; its `Debug` prints
  nothing. The
  layer `per_ip_limit` sits inside the request-id layer and in front of
  every route and the fallback, so a `429` is logged like any other answer;
  it hands the handlers the `ClientKey`, never the address. The client
  address is the `ConnectInfo` peer; when the peer is in `trusted_proxies`
  (exact addresses), it is the right-most `X-Forwarded-For` entry that is
  not a trusted proxy (several header lines form one list; an entry may
  carry a port), and the peer when there is none or an unparsable entry, an
  empty one or a non-ASCII line is reached first. A router served without
  `ConnectInfo` answers `500`. `tracked_keys()` lists the HMACs held, for
  audits and tests.
  The `ah-auth` side: `KeyedRateLimiter<K: Hash + Eq>` with `RateLimiter`
  the `IpAddr` alias (every existing caller and test unchanged),
  `check` / `check_limits` returning `RateLimitExceeded { retry_after }`,
  `now()`, `keys()`, `len()` / `is_empty()` / `contains_key()` (for a
  caller's memory cap) and `with_clock(ManualClock)` (several limiters on
  one test clock).
- The per-installation limits (BI2b) run in `accept`: after the counters
  update, a report beyond 40 in the hour or 200 in the day returns
  `AuthError::RateLimited` and rolls back; before the group insert, a
  report whose group does not exist from an installation that created 20
  groups today commits the counters only and returns the same error. Both
  answer `429 rate_limited` with `Retry-After` (`IngestError::RateLimited`,
  title and detail fixed). A `429` is not counted in
  `breakage_rejections_daily`, whose reasons are the validator's.
- `src/openapi.rs`: the OpenAPI 3.1 document (`ingest_openapi()`), with the
  report types, the bodies, `Problem` and the `installation_token` bearer
  scheme. The ingest origin does not serve it.
- `src/main.rs`: the binary, `serve-ingest` (`BREAKAGE_INGEST_LISTEN`, the
  URL from `BREAKAGE_INGEST_DATABASE_URL`, served with `ConnectInfo` for
  the per-IP limits, `--trusted-proxies` / `BREAKAGE_INGEST_TRUSTED_PROXIES`
  a comma-separated list of exact proxy addresses, draining on SIGTERM or
  SIGINT), `migrate` (URL from `BREAKAGE_MIGRATE_DATABASE_URL`) and `openapi`.
  URLs are read from the environment only. Log filter `info` by default.

The triage plane (BI3), in the same crate (landed as platform `agents` @
`809e4d7`):

- `ah-auth`: `operator::require_operator_bearer(headers, &base_jwt)` and
  `OperatorAuthError` (`TenantSessionCookie`, `MissingBearer`,
  `InvalidToken`): the boundary check that was `require_operator`'s body,
  moved without a change of behaviour (the same cookie parsing, the exact
  `Bearer` prefix, the operator configuration derived from the platform's).
  `ah-platform-api`'s `admin_handlers::require_operator` calls it and maps
  each variant to the message it answered before. `ah-auth` gains the `http`
  crate (already in the lock) for `HeaderMap`.
- `src/triage/mod.rs`: `triage_router(state)` (the routes of
  [Operator REST](#operator-rest), the `POST` fallback on a group, the
  `:revoke` segment split in the handler because a route segment cannot mix a
  capture and a literal), `TriageState` (the `TriageStore`, the platform
  `JwtConfig`, an injected `Clock`; its `Debug` prints neither), `Permission`
  with `granted_by`, the query, `X-AH-Reason` and body parsing (16 KiB, read
  while streaming). The order is credential, permission, request values,
  store. The request log is the ingest origin's middleware: route template,
  status, outcome; never a note, a reason, a URL or a header.
- `src/triage/model.rs`: `GroupStatus` and `maintainer_may_move` (exactly the
  maintainer edges of [Lifecycle](#lifecycle)), `SortKey`, `RevokeCause`,
  the request and response bodies (`ToSchema`; the CLI deserializes the same
  types) and their validation (`is_valid_issue_url`, stricter than the
  column's `CHECK`, never looser).
- `src/triage/store.rs`: `TriageStore` over the `breakage_triage` login. Each
  write and its `breakage_audit_log` row run in one transaction; a status
  change runs under the group's row lock (`SELECT … FOR UPDATE`). Distinct
  reporters and the hashes shown count epochs `epoch_of(now) - 1` and later.
  No query names the installation, epoch or raw report table. A write with
  an `Idempotency-Key` (`IdempotentRequest`) looks up a live record first and
  replays it (`WriteOutcome::Replayed`), otherwise records its response in
  `breakage_request_idempotency` before committing, and rolls back and
  replays when a concurrent request with the key committed first.
- `src/triage/cursor.rs`: the keyset cursor (base64url without padding of the list
  name, the sort value and the id), `src/triage/error.rs`: `TriageError` with
  fixed titles and details per reason, through the ingest origin's shared
  `problem_response`.
- `src/triage_cli.rs` and `src/bin/ah-breakage-triage.rs`: the CLI
  (`Cli`, `run`, `TriageClient`, `OperatorToken` whose `Debug` is redacted,
  `CliError`); `reqwest` moves from a dev-dependency to a dependency and
  `chrono` is added, both already in the lock, so `platform/Cargo.lock`
  gains two dependency edges and no package, and the parent's `Cargo.lock`
  (which resolves `ah-auth` for `ah-rest-server`) gains the `ah-auth` to
  `http` edge.
- `src/main.rs`: `serve-triage` and the refusal in `serve-ingest` (see
  [Running the service](#running-the-service)); `openapi --triage`
  (`triage_openapi()` in `src/openapi.rs`, with the `operator_token` bearer
  scheme).
- `migrations/postgres/20261023000002_triage_plane.{up,down}.sql`: the real
  body of `breakage_revoke_reporter(bytea, text)` (`CREATE OR REPLACE`, which
  keeps the owner and the grants; HMAC-SHA-256 with the built-in `sha256()`,
  RFC 2104 pads over the zero-padded 32-byte key, `uuid_send(id)` as the id
  bytes, so no extension; a malformed hash or cause raises SQLSTATE `22023`);
  a replacement of the genesis `CHECK` on `breakage_groups.issue_url`, which
  could never pass: `{1,500}` exceeds PostgreSQL's repetition limit of 255,
  so every non-`NULL` link raised `invalid regular expression` (the schema
  sketch above shows the replacement); the index
  `breakage_audit_log (target, id)` behind a group's status history;
  `breakage_request_idempotency` (operator, operation, canonical path, key,
  body and reason hashes, the response, creation and expiry; a group write's
  row references its group `ON DELETE CASCADE`, so a group's retention also
  removes the stored responses quoting its notes; owned by `breakage_owner`,
  `SELECT, INSERT, UPDATE` for `breakage_triage` only); and the function's
  `search_path` pinned as `pg_catalog, public, pg_temp`, because without
  `pg_temp` named last PostgreSQL searches the caller's temporary tables
  first, and the triage login could shadow the epoch and installation tables
  with its own. The checksum manifest gains the two lines and its pinned
  hash moves.

Retention, epochs, the regression rule and the metrics (BI4), in the same
crate (landed as platform `agents` @ `bcb2def`):

- `src/regression.rs`: `automatic_transition` (the pure rule of
  [Lifecycle](#lifecycle)), `AutomaticTransition` (`Regressed`, `Reopened`),
  `REGRESSION_GRACE_SECONDS`, and `compare_release_versions`, SemVer 2.0.0
  §11 precedence over the release grammar (no new dependency): a
  pre-release precedes its release, the tags compare in ASCII order
  (`alpha` < `beta` < `dev` < `rc`), and `rc` < `rc.1` < `rc.10`. So a group
  fixed in `0.8.0` does not regress on any `0.8.0-*` report. A stored
  `fixed_in_version` outside the grammar falls back to the grace branch.
- `src/store.rs`: step 5 of `accept` returns the group's lifecycle fields
  under its row lock, and step 5a applies the rule
  (`AcceptOutcome::transition`); `AuthError::RateLimited` gains `limit`.
- `src/retention.rs`: `RetentionJob` (`new(pool)`, `with_clock`,
  `with_batch_size`, `run` → `RetentionRun::{Completed(RetentionReport),
Skipped}`), the periods as constants, `RETENTION_LOCK_KEY` (a session
  advisory lock on a connection detached from the pool, after
  `SET ROLE breakage_owner`). Each statement deletes at most a batch by
  row id (a TID scan over `= ANY(ARRAY(...))`) and restates its condition; the
  epoch fold deletes reporter rows and adds their counts to
  `reporters_by_epoch."<epoch>"` in one statement, then the epoch's raw
  reports go, then the key.
- `src/metrics.rs`: `IngestMetrics` (the in-memory increments; `flush`
  keeps them on failure), the ingest router's counting middleware (outside
  the per-IP layer), `Route`, `RateLimitKind`, `DeletionCause`,
  `render_exposition` and `FLUSH_INTERVAL` (15 s); the triage router serves
  `GET /metrics` (`triage::METRICS_PATH`).
- `src/main.rs`: the `retention` subcommand; `serve-ingest` flushes the
  metrics periodically and after draining.
- `migrations/postgres/20261023000003_retention_metrics.{up,down}.sql`:
  `breakage_metric_counters` (owned by `breakage_owner`; `SELECT, INSERT,
UPDATE` for `breakage_ingest`, `SELECT` for `breakage_triage`; label
  character set `CHECK`) and `breakage_record_automatic_status_change(uuid,
text, text, text, timestamptz)` (`SECURITY DEFINER`, `search_path`
  `pg_catalog, public, pg_temp`, `EXECUTE` for `breakage_ingest` only),
  which writes the audit row of an automatic change only for one of the two
  automatic edges, at a whole hour, of a group whose stored state is that
  edge's result. The checksum manifest gains two lines and its pinned hash
  moves.

The client runtime (BI5), behind the `client` feature (measured on
`agents` @ `19a13bf3e` plus BI5, reviewed). The feature
adds the optional dependencies `ah-config-types`, `reqwest`, `tokio` and
`rand` and nothing else; `uuid` was not needed, since the installation id is
the service's to draw:

- `ah-config-types/src/breakage_reports.rs`: `BreakageReportsConfig` (the
  section, in `config-core`'s `SchemaRoot` and the published schema),
  `BreakageReportsLayer::from_layer_document` (one `config_core::ResolvedLayer`
  with its loaded tier), `resolve_breakage_reports(layers, enforced)` (the
  four keys through `apply_policy_floor`; for a pinned key, or a pinned
  `breakage-reports` table, only the lowest layer naming it is read, so the
  pin binds even on unmasked layers) and `DEFAULT_ENDPOINT` (`None`).
  `policy_floor.rs` declares the four keys.
- `src/client/gate.rs`: `ConsentGate` (`new(layers, enforced,
kill_switches)`, `decide(receipt)`), `GateDecision` (`mode`, `endpoints`,
  `subsystems`, `resolved`), `GateMode` (`Send`, `DryRun`, `Off(OffReason)`),
  `OffReason` (`kill_switch`, `do_not_track`, `enforced_off`, `not_enabled`,
  `no_consent`, `consent_outdated`, `no_endpoint`, `invalid_endpoint`, in that
  order of precedence), `KillSwitches` (`from_process_env`, `from_lookup`),
  `SubsystemFilter` and `Endpoints` (the three routes below the configured
  report route). A dry run needs no consent receipt, since nothing leaves the
  host.
- `src/client/consent.rs`: `CONSENT_TEXT`, `CONSENT_TEXT_VERSION` (1) and
  `ConsentReceipt` (version and date; one for another version reads as
  `consent_outdated`).
- `src/client/credential.rs`: `InstallationToken` (the service's strict
  grammar, `Debug` redacted, no `Display`, its value read only by the
  transport), `InstallationRecord` (`token`, `consent`, `stopped`),
  `InstallationStore` (`installation.json`: a `0700` directory, an exclusively
  created `0600` temporary file renamed into place, a group- or
  world-readable file narrowed back to `0600` on read and a widened
  directory back to `0700` on write, 64 KiB read cap),
  `StoppedReason` and `default_state_dir`. The stop reason is persisted so a
  restart does not resend with a refused credential.
- `src/client/local_log.rs`: `LocalLog` (`append`, `read_lines`, `delete`):
  the report bytes are copied into the line, not re-serialized; outcomes
  `accepted`, `duplicate`, `dry_run`, `dropped_queue_full`,
  `retry_exhausted`, `subsystem_not_allowed`, or a reason code (anything
  else from the network becomes `unrecognized_reason`); rotation to
  `log.jsonl.1` before a line would pass 1 MiB.
- `src/client/outbox.rs`: `Outbox` (the `HourlyAggregator` with the
  `ReportingClient` and the injected timer; `record` applies the subsystem
  filter, `preview` returns the canonical bytes of the unsent reports).
- `src/client/sender.rs`: `Sender` (`decide`, `run_cycle`: sleep to the hour
  boundary, close the window there so `preview` is final, sleep 0-600 s,
  decide, `drain`), `register_installation`, `opt_out` (`OptOutReport`,
  `ServiceDeletion`, `NotDeletedReason`) and `backoff_delay`: uniform in
  `[max(60, upper / 2), upper]`, `upper = min(120 · 2^retry, 3600)` seconds,
  which keeps every wait between 1 minute and 1 hour with equal jitter. The
  24-hour budget covers every retry of one report, `Retry-After` waits
  included; a `Retry-After` is honoured between 1 minute and 24 hours, so
  `Retry-After: 0` cannot turn one report into a request every 2 seconds.
  A transient failure of the re-registration (`429`, `5xx`, no
  answer) is retried like the report; another refusal stops as
  `installation_unknown`. A status the spec does not list (a redirect, which
  is never followed, or `404`) is dropped as `http_<status>`. Every body is
  validated again at send time. Before every request, and again after each
  answer, the installation file is read back: if it is gone (an opt-out
  while a report was being retried), holds another token, is stopped or
  lacks a current consent receipt, the drain ends (`withdrawn`) with no
  further request, log line, re-registration or write, so a withdrawal is
  honoured within one wait and a late save cannot recreate a deleted
  credential. `opt_out` deletes the local file even when it is malformed or
  not a regular file.
- `src/client/transport.rs`: `HttpTransport` (`reqwest`, rustls, no
  redirects, 10 s connect and 30 s request timeouts, 16 KiB answer cap; only
  the problem's reason code is read). A loopback endpoint is reached without
  any proxy, so an `HTTP_PROXY` never sees the token over plain `http://`;
  other endpoints honour the environment's proxy settings, which see only
  the TLS tunnel.
- `src/client/time.rs`: `Timer` (`now_unix`, `sleep`), `SystemTimer`,
  `RandomSource` (`up_to`), `OsRandom`.

The daemon's outbox and `ah breakage-reports` (BI5b, on `agents` @
`88eb4d8e0` plus BI5b, reviewed; the BI5b test binaries below pass there):

- `ah-breakage-report/src/builder.rs`: the event's wire form,
  `BreakageEvent::to_json_bytes` and `from_json_bytes`: the report's members
  without `client`, `window_start` and `occurrences`, plus the optional
  `component_version` and `changed_fields_truncated`. Reading one applies
  what the service applies to a report: the 8 KiB cap, strict JSON (a
  repeated member is refused), a closed member set, then the real validator
  over the builder's probe report. Nothing is repaired (unsorted or
  duplicate changed fields and a `component_version` the builder would drop
  are refused), and the `Rejection`'s pointer is into the event.
- `ah-breakage-report/src/client/service.rs`: `OutboxService` (one per
  daemon: the `Outbox` behind a mutex, the `InstallationStore`, a
  `GateSource`): `submit` (an event's wire form into the outbox under the
  last gate's subsystem allow-list; a refused event is not counted),
  `preview` (the gate rebuilt, an hour that has ended closed, the exact
  bodies, the open keys and drop counters), `run_sender` (forever
  `Sender::run_cycle_with`, with the gate rebuilt at the moment of deciding,
  after the hour and the 0-10 minute waits, so a force-off or opt-out during
  the wait counts) and `closed_gate` (what a gate source returns when the
  configuration cannot be read: off). `Sender::run_cycle` is now
  `run_cycle_with` over a fixed gate; the sender still reads the
  installation file before each request.
- `ah-rest-server/src/handlers/breakage_reports.rs`:
  `POST /api/v1/breakage-reports/outbox` (`202 {outcome}`: `new_key`, `counted`,
  `overflow`, `clock_out_of_range`, `subsystem_not_allowed`; `422` with the
  reason code and pointer in the detail, never the value; `400` for a body
  that is not JSON; `413` above the cap; a 16 KiB extractor limit) and
  `GET /api/v1/breakage-reports/preview`
  (`{mode, off_reason, reports, open_keys, stats}`, each report a JSON string holding the exact bytes,
  so that re-encoding the answer cannot change them). Both answer `503`
  where no outbox is installed (`ServerConfig::breakage_reports`, `None` by
  default), and are mounted on the open server only.
- `ah-rest-server/src/data_auth.rs`: `is_breakage_reports_route` and
  `authorize_breakage_reports_route`, run first by the data-auth layer: the
  GUI token, a REST credential when REST authentication is configured (the
  tenant middleware validates it) and the WebUI cookie for `GET` only; a
  session capability token or an SDK token is `403`; no credential, an
  unknown scheme, an unknown GUI token or an unverifiable REST credential is
  `401`; a multi-tenant deployment has no outbox.
- `ah-cli/src/breakage_reports_cmd.rs`: `Commands::BreakageReports`
  (`status`, `enable [--yes]`, `disable [--keep-log]`,
  `preview [--example]`, `log`; `--json` is the global flag).
  `preview --example` prints the [Example](#example) dated the hour it is
  printed in and validated against the system clock: the example's own
  fixed `window_start` would be refused as `timestamp_out_of_range` 7 days
  later. Every other member is the example's.
  `gate_from_config`
  builds the `ConsentGate` from `ConfigResult::effective` (every layer's
  section with its tier) and `Provenance::enforced`, the same way for the
  command and the daemon. `enable` refuses a pinned `enabled = false` with
  "cannot change 'breakage-reports.enabled': it is enforced by system
  configuration" before showing the text, registering or writing anything;
  without `--yes` it asks `[y/N]` on a terminal and refuses when stdin is
  not one; an installation that is not stopped is kept (its receipt
  renewed), otherwise a new one is registered; then the user file gets
  `enabled = true`. `disable` runs `opt_out`, then writes `enabled = false`
  (not when the key is pinned) and says whether the service row was
  deleted. `status --json` reports `state` (`on`, `dry_run`, `off`,
  `stopped`) and `reason` (an `OffReason` or a `StoppedReason`), the
  resolved keys, the consent receipt and the running daemon's outbox.
  `preview` asks the running daemon (`GET …/preview` with a
  connection-bound GUI token; a daemon is never started for it) and prints
  each body on its own line on stdout, the summary on stderr.
  `daemon_outbox_service` and `spawn_daemon_sender` are the daemon's: the
  device daemon (`UnifiedServerConfig::account_limits_scheduler`, the flag
  that already marks it) installs the service with `Component::Daemon`,
  this build's version and OS family, a gate source that reloads the
  configuration (`load_config`) and fails closed, and runs the sender on a
  detached task. Servers install none.

The admin WebUI triage page (BI6; details in [WebUI page](#webui-page)):

- `platform/src/viewmodel/admin-breakage-vm.ts`: `buildGroupQuery` (the
  filter form to a `BreakageGroupQuery`), `BreakageGroupPager` (paging over
  `next_cursor`), `allowedActions` and `ACTION_TARGET` (the maintainer
  edges), `triageControls` (enabled, or disabled with the reason),
  `buildStatusPatch` (the `PATCH` body), `noteError`, `IdempotencyKeys`,
  `buildVersionChart`, `occurrencesLabel`, `isSafeIssueUrl`,
  `problemMessage`.
- `platform/src/admin/BreakageGroupsPage.tsx`, `BreakageGroupDetailPage.tsx`,
  `BreakageStatusBadge.tsx`; the `BreakageTriageApi` and `AdminPlaneApi`
  seam in `types.ts`, exported from `index.ts`; stories in
  `platform/src/stories/admin/Breakage*.stories.tsx` over the invented data
  and in-memory API of `breakage-fixtures.ts`.
- `webui/admin/src/adminApiClient.ts`: the triage slice over
  `/operator/v1/breakage/*` on the admin origin (`BreakageRequestError`
  carries the status and the problem's reason); `AdminApp.tsx`: the two
  routes; `vite.config.ts`: the dev and preview path rule.
- `js-libs/rest-client/src/types.ts`: the wire types;
  `js-libs/platform-contract/src/admin/index.tsx`: the open-source stubs.

The end-to-end check and the deployment (BI7; details in
[Deployment](#deployment)):

- `platform/crates/ah-breakage-ingest/tests/client_e2e_pg.rs`: the client
  runtime of `ah-breakage-report` (a dev-dependency with `client`, beside
  `utoipa` and `test-registry`; the production binary never links it)
  against the real ingest router over an ephemeral PostgreSQL. One
  `SharedClock` is both the service's `Clock` and the client's `Timer`.
- `nix/nixos-modules/ah-breakage-ingest.nix`
  (`services.agent-harbor.breakage-ingest`) and its evaluation test
  `nix/nixos-modules/tests/ah-breakage-ingest-eval-test.nix` (the flake
  check `ah-breakage-ingest-eval-test`); the module is in
  `nixosModules.default` and exported as `nixosModules.ah-breakage-ingest`.
  `platform/specs/Platform-Deployment-Topology.md` lists the service
  (component 9) and its secret.
- The local database URLs put the role in the `user` parameter
  (`postgresql:///breakage?host=/run/postgresql&user=breakage_ingest`):
  sqlx 0.8 parses the URL with the `url` crate, which refuses
  `postgresql://role@/db` (`EmptyHost`: credentials with an empty host).
  The access point's documented example and the admin API VM test use that
  form; recorded as
  `issues/2026-10-24-the-documented-unix-socket-database-url-of-the-access-point-is-refused-by-sqlx.org`.

## Key Integration Tests

All in `crates/ah-breakage-report/tests/`, run with
`just test-rust-package ah-breakage-report`:

- `schema.rs`: `test_bi1_report_v1_round_trips_and_refuses_unknown_fields`
  (the example above round-trips byte-identically; an unknown member at each
  level is refused with the enclosing object's pointer and never echoed),
  `test_bi1_parse_failures_map_to_reason_codes_without_messages`,
  `test_bi1_field_rules_registry_and_consistency`.
- `privacy.rs`: `test_bi1_validator_refuses_each_forbidden_class` (each
  class of [Test obligations](#test-obligations) is refused with its reason,
  the refusal holds none of the fixture's markers, and the same report with
  an allowed value validates),
  `test_bi1_validator_is_total_and_never_echoes_on_arbitrary_input` (seeded
  random and mutated inputs never panic, and every refusal pointer holds
  schema member names and indexes only).
- `corpus.rs`: `test_bi1_detectors_accept_every_known_parser_path`,
  `test_bi1_detectors_refuse_random_token_corpus`.
- `registry.rs`: `test_bi1_registry_matches_snapshot`,
  `test_bi1_registry_account_limits_entry_matches_the_model`.
- `dependency_closure.rs`:
  `test_bi1_default_features_reach_no_network_or_credentials` (since BI1b it
  also requires `sha2` in the closure; since BI5b, when workspace members
  enable `client`, `cargo metadata` unifies it into the graph, so taint is
  computed with the crate's own optional edges removed, and a name also
  declared non-optional is never treated as optional; a temporary
  non-optional `ah-credentials` makes it fail with 92 violations),
  `test_bi1_sources_name_no_io_or_network_api`.
- `builder.rs` (BI1b): `test_bi1b_builder_output_always_validates` (5,000
  seeded cases of arbitrary parser-side keys, dynamic markers, array
  positions, error classes and expectations on every registered tuple:
  honest input always builds, every key failing the grammar or a detector
  becomes `*`, and every aggregated report passes `validate_report`),
  `test_bi1b_builder_refuses_arbitrary_tuples_rather_than_emitting_them`.
- `fingerprint.rs` (BI1b):
  `test_bi1b_shape_fingerprint_and_group_key_are_canonical` (golden vectors
  for the example and the empty list, computed independently).
- `aggregate.rs` (BI1b): `test_bi1b_aggregation_is_bounded_per_hour`.
- `dependency_closure.rs` (BI5): `test_bi5_client_feature_is_the_only_path_to_network`
  (the manifest's split, the client closure reaching the HTTP stack only
  through the optional dependencies and never `ah-credentials`, the client
  sources only under the gated `src/client/`).

The client runtime's (BI5), run with
`just test-rust-package ah-breakage-report --features client` (the two files
declare `required-features = ["client"]`), against the loopback fixture
server of `tests/client_common/mod.rs` (the real validator, scripted
statuses; justified there, see [Tests and fixtures](#tests-and-fixtures)):

- `client_gate.rs`: `test_bi5_nothing_is_sent_without_consent` (`enabled =
false`, no receipt, an outdated receipt, `AH_DISABLE_BREAKAGE_REPORTS`,
  `DO_NOT_TRACK=1`, a dry run, the administrator's pin and a repository's
  `enabled = true` through the real `config-core` loader: no request, the
  reports kept for `preview`; then a repository endpoint receives nothing
  while the trusted one gets every report, the positive control).
- `client_sender.rs`: `test_bi5_sender_handles_each_status`,
  `test_bi5_preview_matches_sent_bytes_and_log` (also the rotation at 1 MiB
  and the 0-10 minute delay of `run_cycle`),
  `test_bi5_installation_credential_is_private`,
  `test_bi5_opt_out_deletes_locally_and_works_offline` (also an opt-out
  during a retry: no request, log line or write after it).
- `crates/ah-config-types/tests/breakage_reports_floor.rs`:
  `test_bi5_repo_scope_cannot_enable_or_redirect`.

The daemon's outbox and the command's (BI5b; passing on `agents` @
`88eb4d8e0` plus BI5b, 2026-10-24, each binary run alone with
`just test-rust-package-focused <crate> --test <binary>`), against
the same loopback fixture server (included by path; justified in each
file's header):

- `crates/ah-rest-server/tests/breakage_reports_outbox.rs`, run with
  `just test-rust-package ah-rest-server -E 'binary(breakage_reports_outbox)'`:
  `test_bi5b_daemon_outbox_route_validates_events` (the real server and
  data-auth layer: a GUI token's event accepted, then counted; a synthetic
  secret in a field path `422 secret_detected` with no outbox entry and no
  echo; an unregistered surface `422`, a non-JSON body `400`; a session
  capability token `403`; no credential, an unknown scheme, a forged GUI
  token and an unverifiable `Bearer` `401`; the WebUI cookie on the `POST` `403`, with or without
  `Sec-Fetch-Site: same-origin`, and `200` on the preview; the preview's own
  refusals; a
  scan of the captured server log for the secret's marker, with a positive
  control), `test_bi5b_preview_bytes_equal_sent_bytes` (events posted
  through the route, the preview after the hour, one sender cycle with the
  gate rebuilt from the real configuration files: the bodies the fixture
  received equal the previewed bytes, the real validator accepted each, and
  the local log holds them).
- `crates/ah-cli/tests/breakage_reports_cli.rs` (the real `ah` binary in a
  private namespace), run with
  `just test-rust-package ah-cli -E 'binary(breakage_reports_cli)'`:
  `test_bi5b_cli_enable_refused_when_enforced` (a pinned `enabled = false`:
  `enable --yes` fails with the enforced message, no receipt, no request,
  no write; `status --json` names `enforced_off`; the same namespace
  without the pin enables, the positive control),
  `test_bi5b_cli_enable_disable_round_trip` (`enable` without `--yes` off a
  terminal refuses; `enable --yes` registers once, writes the `0600` file
  in a `0700` directory with consent text version 1, sets `enabled`;
  `status` is `on`; `log` prints the log; `disable` sends `DELETE self`
  with the token, removes the file and the log and sets `enabled = false`;
  with the fixture stopped, `disable` still removes the local state and
  says the service-side installation was not deleted; neither token appears
  in any command's output or in any file left in the namespace).
- `ah-breakage-report/src/builder.rs` unit test
  `wire_form_round_trips_and_refuses_what_build_would_repair`.

The ingest service's (BI2), in `platform/crates/ah-breakage-ingest/tests/`, run
with `just test-rust-package ah-breakage-ingest` against an ephemeral
Postgres (each `*_pg` test creates, migrates and drops its own database and
fails, rather than skips, without `DATABASE_URL`):

- `ingest_pg.rs`: `test_bi2_accepts_groups_and_counts_reports_pg`,
  `test_bi2_same_natural_key_is_duplicate_pg`,
  `test_bi2_established_needs_four_registration_days_pg`.
- `privacy_pg.rs`: `test_bi2_refused_reports_persist_and_log_nothing_pg`
  (the forbidden classes of [Test obligations](#test-obligations), each
  refused by the service with its reason and pointer; no table but the
  refusal counter changes and that counter rises by one; a scan of the
  captured log and a `pg_dump` finds none of the markers, the token, its
  secret or the installation id; vacuity guards for both scans and for the
  accept path).
- `schema_pg.rs`: `test_bi2_schema_has_no_identifying_columns_pg`,
  `test_bi2_migrates_as_a_createrole_database_owner_pg`.
- `installations_pg.rs`: `test_bi2_installation_token_lifecycle_pg`.
- `http.rs`: `test_bi2_body_limit_and_media_type` (against an unreachable
  database, so these answers provably need none),
  `test_bi2_openapi_document_lists_the_ingest_routes`.
- `migration_policy.rs`: the checksum pins, forward-only numbering, and the
  agreement of the platform hook's `--checksum` with the Rust normalizer.

The triage plane's (BI3), same crate and recipe:

- `triage_pg.rs`: `test_bi3_triage_lifecycle_and_filters_pg` (groups seeded
  through the ingest router; every filter and sort; pages of 2 equal one page
  for each sort, and a group created between pages neither repeats nor skips
  a row; the lifecycle with its refusals; notes; issue links up to the
  longest the `CHECK` stores; the detail; refusal counts; no list or write
  response holds an installation id, a secret hash, a group key or a
  reporter hash), `test_bi3_triage_refuses_tenant_credentials_and_non_mfa_writes_pg`
  (every route with no credential, an installation token, a tenant JWT,
  another platform's operator JWT and the tenant cookie; reads without `mfa`,
  every write `403`; nothing changed), `test_bi3_mutations_are_audited_without_note_text_pg`
  (one row per mutation with its detail, none for a refusal, the note's text
  only in the notes table and never in the audit or service log, the log
  append-only for the superuser and the triage login),
  `test_bi3_revoke_by_reporter_hash_pg` (the shown hashes equal an
  independent HMAC, the revoked installation answers `403
installation_revoked` and the others report on, `reporter_not_found`,
  `reason_required`, a second revocation keeps the first, the triage login
  is refused the installation, epoch and raw report tables, two newer epochs
  retire a hash, and temporary tables shadowing the epoch and installation
  tables are not read by the definer function),
  `test_bi3_idempotency_key_replays_writes_pg` (a retried note with the same
  key is stored and audited once and answered with the first response, also
  for a differently spelled equal body; another body or reason `409
idempotency_key_reused_with_different_payload`; keys per operator and per
  path; 8 concurrent retries write one note; malformed keys `422`; a keyed
  group change replays after the group moved on, also by the `POST`
  fallback; a revocation retry audits once; after 24 hours the key starts
  anew; the key is never logged; deleting a group deletes its records).
- `triage_cli_pg.rs`: `test_bi3_triage_cli_against_real_service_pg` (the real
  binary with a clean environment: `list --json` with filters, `show`, `ack`,
  `resolve --fixed-in`, `note` from stdin, `link`, the token from a file and
  from `AH_OPERATOR_TOKEN`, failures as exit status 1 with the reason, no
  token flag, no plain http off loopback, the token in no argument and no
  output; the writes audited; the library entry point in process).
- `processes.rs`: `test_bi3_ingest_process_holds_no_jwt_secret` (the real
  binary), `test_bi3_triage_openapi_document_lists_the_triage_routes`.
- `ah-auth`'s `operator::tests::test_require_operator_bearer_boundary`, and
  `ah-platform-api`'s `admin_plane_boundary` suite, unmodified.

BI4's, same crate and recipe:

- `retention_pg.rs`: `test_bi4_retention_deletes_on_schedule_pg` (each
  period at the day before and the day it is due, every run repeated to
  prove idempotence, the metrics equal to what was deleted),
  `test_bi4_epoch_key_destruction_unlinks_reporters_pg` (the fold with a
  batch of one, the key `NULL`, no dump byte holding an old hash, no
  remaining key recomputing one, the revocation function not finding it, a
  new hash in the new epoch), `test_bi4_retention_runs_once_at_a_time_pg`
  (a held lock skips, two concurrent replicas delete and count each row
  once, the ingest login cannot run the job).
- `regression_pg.rs`: `test_bi4_regression_rule_reopens_only_matching_reports_pg`
  (both branches of the rule, the grace, `ignored_until`, the audit rows,
  the function refusing forged calls and the triage login).
- `metrics_pg.rs`: `test_bi4_metrics_carry_no_content_pg` (expected values
  after real traffic; every name and label value in its closed vocabulary;
  no marker, token, id, hash, key, address or version in the exposition).
- `schema_pg.rs` extended with the new table, grants and function.

BI6's (measured 2026-10-24 on agent-harbor `agents` @ `d5cc40385` plus the
BI6 changes, with platform at the tree landed as `agents` @ `50a7ef9`; the
review re-ran each one there after its fixes):

- `platform/src/viewmodel/__tests__/admin-breakage-vm.test.ts`, run by
  webui/app's vitest from `webui/app` (`npx vitest run` with the file's
  path): "admin breakage view model filters, sorts and pages groups" (blank
  filters left out, statuses in lifecycle order, `seen_since` as the start
  of the day; paging follows `next_cursor` with the same filters and sort,
  drops a repeated id, stops on the last page, and discards a late answer to
  a superseded query; a refusal kept with its reason); "admin breakage view model maps a status change
  to the PATCH body along the lifecycle edges" (the edges, the fixed-in
  version grammar, the future ignore-until day, one idempotency key per
  change kept until it succeeds, the note rules); "admin breakage view model disables the controls
  with the reason for an operator without mfa" (also after a service
  `403`); "admin breakage view model labels occurrence sums 'at least'" (and the chart's per-day,
  per-version sums with gap days); "admin breakage view model renders only https issue links the
  service accepts". The one stand-in, for `listBreakageGroups`, is justified
  in the file header. 5 passed.
- `webui/e2e-tests/tests/admin/e2e_admin_breakage_triage.spec.ts`, run from
  `webui/e2e-tests` with `./start-servers.sh` and the spec's path, no mocks:
  `e2e_admin_breakage_triage_flow` (the seeded groups, each sum "at least";
  the provider filter; the group's counts, reporter counts and per-version
  chart; resolve with fixed-in `0.7.4`; a note; both writes carrying an
  `Idempotency-Key`; the list's status and status filter reflecting the
  change; the service's stored state) and
  `e2e_admin_breakage_controls_disabled_without_mfa` (the reason shown,
  every control disabled, no reporter hashes, and the service refusing the
  same write `403 permission_denied`): 2 passed. With `--repeat-each=2` and
  `--workers=1`, which makes the second run find the group resolved and
  reopen it first, 4 passed. Removing the `Idempotency-Key` header from the
  client makes the flow test fail. The review's run, after its fixes: 2
  passed; `e2e_admin_hosted_auth_boundary` 2 passed; `just
webui-admin-build` (the bundle carries the real pages) and `just
webui-storybook-build` (the five breakage stories) built.
- Review fixes: the run's operator-token secret reached every server the
  harness started after the breakage stack (it was exported to the shell);
  it is now passed to the Playwright run alone. The dev-server path rule
  matched any path starting with `/operator/v1/breakage`; it now forwards
  only `/operator/v1/breakage/…`. Found alongside, not fixed here: the M12
  customer links double the `/admin` prefix in the admin artifact
  (`platform/issues/2026-10-24-admin-customer-links-double-the-admin-prefix-in-the-admin-artifact.md`).

BI7's (measured 2026-10-24 on agent-harbor `agents` @ `123df81da` with
platform `agents` @ `50a7ef9`, both plus the uncommitted BI7 changes, macOS;
re-measured in review with the test landed as platform `agents` @ `1c92a3a`
and the review's changes to the module):

- `platform/crates/ah-breakage-ingest/tests/client_e2e_pg.rs`,
  `test_bi7_client_runtime_against_real_service_pg`, run by
  `just test-platform-package ah-breakage-ingest`: registration through
  `register_installation` (the real store authenticates the token); one
  `Sender::run_cycle` over an outbox holding twelve `breakage-selftest`
  events and one `account-limits` event, with the service paused by its own
  switch (`IngestState::set_paused`): the first request is answered
  `503 ingest_paused`, the sender waits exactly the `Retry-After` (300 s on the
  injected clock, during which the pause is lifted), resends, and delivers
  both reports in three requests, 2 s apart; the triage store shows the two
  groups (the selftest one with occurrences at least 10), the local log two
  `accepted` lines. A restarted client that aggregated the same events
  builds the same bytes and gets `duplicate` twice; no count changes.
  `opt_out` deletes the installation: `BreakageStore::authenticate` answers
  unknown, the row is gone, a request with the old token is
  `401 installation_unknown`, the group counts stay, and the captured service log
  holds neither the token nor its secret. Nothing is mocked; the shared clock
  and the seeded generator are justified in the file header. Passed, and
  51/51 for the crate. Negative control: with the pause not set, the test
  fails on the request count (`(2, 0, 2, None)` against `(2, 0, 3, None)`).
- `test_bi7_cli_preview_example_validates_now` and
  `test_bi7_example_report_is_dated_the_hour_it_is_printed_in` in
  `crates/ah-cli/tests/breakage_reports_cli.rs` cover the `preview --example`
  fix: passed (4/4 for the file) on a Linux host, and both failed with the
  fixed hour restored.
- `nix/nixos-modules/tests/ah-breakage-ingest-eval-test.nix`, evaluated
  with `nix eval` for `x86_64-linux` (no Linux builder was used, so the
  check derivation itself was not built): no findings, and the whole
  system of the test's proxy configuration instantiates
  (`system.build.toplevel.drvPath`). Negative control: putting
  `$remote_addr` in the log format, appending to `X-Forwarded-For`, dropping
  the operator origin's `deny all`, removing the unspecified-listener
  refusal and running retention as the ingest user each produce their
  finding; in review, `forceSSL` in place of `onlySSL` produces four
  findings and the plain-HTTP vhost without its log configuration one.

## Assumptions

- The maintainers operate one hosted ingest service for the whole fleet;
  self-hosters who want their own can run the same binary and point
  `breakage-reports.endpoint` at it from a trusted configuration scope.
- Provider field names are not personal data in themselves. Where a provider
  keys a map by a personal or account identifier, the parser declares that
  position dynamic, and the detectors catch the cases it misses.
- The operator plane's credential (operator-audience JWTs) will be issued in
  production by the Operator Console work; until then BI3 relies on an
  interim issuance (see Open Questions).

## Open Questions

1. **Decision Needed: the hosted ingest origin.** The default
   `breakage-reports.endpoint` compiled into release builds needs a host name
   on the product's domain, and the front proxy in front of it must drop the
   client address from its logs. Proposed: a dedicated subdomain for the
   ingest origin, separate from the platform API origin, so its logging
   policy can differ. Until it is decided, `DEFAULT_ENDPOINT` stays `None`
   and the deployment module takes the name as `frontProxy.ingest.domain`
   (see [Deployment](#deployment)). If the origin is served through the
   Cloudflare edge, the edge's own request logs are a second place a client
   address could be kept, which the decision must also cover.
2. **Decision Needed: operator token issuance before the Operator Console.**
   Nothing issues operator-audience tokens in production today
   (`create_operator_token` is called only from tests). Options:
   - Option A (proposed): BI3 ships with operator JWT validation only, and
     the triage origin is deployed when the Operator Console's issuance
     lands; until then maintainers use the triage CLI against a staging
     deployment with tokens minted by the deployment's operators.
   - Option B: an interim static bearer token list in the style of
     `ah-admin-api`'s `ADMIN_API_BEARER_TOKENS` (which holds plaintext tokens
     in the environment), but configured as SHA-256 hashes, removed once
     operator JWTs are issued. It would also remove the need for the triage
     process to hold the platform JWT secret in the interim.
3. **Decision Needed: Sybil resistance at registration.** Per-IP limits and
   the 72-hour "established" rule raise the cost of fabricated breadth but do
   not stop an attacker with many addresses. A small proof of work on
   registration would raise it further at the cost of a slower opt-in.
   Proposed: not in v1; revisit if the rejection or registration metrics show
   abuse.
4. **Decision Needed: the PRD role mapping.** The proposed mapping of
   `breakage.read`, `breakage.triage` and `breakage.revoke` onto the
   Operator Console roles needs the PRD owner's confirmation, and perhaps a
   dedicated triage role.
5. **Decision Needed: `DO_NOT_TRACK`.** Honoring `DO_NOT_TRACK=1` as a kill
   switch is proposed; it would be the first use of that convention in AH.
6. **Decision Needed: GUI opt-in.** Whether the WebUI and the Electron app
   offer the toggle in the first release, or only the CLI.
7. **Decision Needed: registry-closed field paths.** Today the client names
   only expected members, and the service can check that only heuristically
   (detectors DS1-DS8). If each `SurfaceSpec` also listed the field paths
   its parser expects, every string in a report would be a closed
   vocabulary, the service would refuse any other path outright, and the
   detectors would become a second line. The cost is that every parser
   change adds registry entries and is deployed server first, as surfaces
   already are. Proposed: adopt it once the account limits parsers settle;
   the v1 schema needs no change for it.
8. **Decision Needed: occurrence precision.** Proposed: powers of ten (see
   [Fields](#fields)), so an exact per-hour count does not measure the
   operator's agent use. If maintainers find the buckets too coarse, the
   alternative is exact counts on the active paths only.

## Planned Changes

All of this document except BI1, BI1b, BI2, BI2b, BI3, BI4, BI5, BI5b, BI6
and the BI7 end-to-end test and deployment module is planned work. The milestones in
[2026-10-23-Breakage-Ingestion-API.milestones.org](../milestones/2026-10-23-Breakage-Ingestion-API.milestones.org)
implement it in dependency order:

1. **The contract (BI1, BI1b).** `ah-breakage-report`: the closed types, the
   registry, the validator and detectors with the privacy and corpus tests
   (BI1, implemented; see [Implementation](#implementation)); the field path
   builder, the fingerprint and the aggregation (BI1b, implemented). No
   network.
2. **The service (BI2-BI4).** Ingest with registration, authentication,
   storage and grouping (BI2, implemented); the rate limits (BI2b,
   implemented); operator triage REST and the triage CLI (BI3, implemented);
   retention, epoch rotation, the regression rule and metrics (BI4, implemented).
3. **The client (BI5, BI5b).** Configuration keys and the policy floor, the
   consent gate, the outbox, the sender and the local log (BI5,
   implemented); the daemon's outbox route and
   `ah breakage-reports` (BI5b).
4. **The WebUI page (BI6).**
5. **End to end and deployment (BI7).** The client runtime against the real
   service and the deployment module (implemented), and the live deployment
   checks (pending, with the default endpoint of Open Question 1).

The account limits wiring (drift detail, status detail, the scheduler, the
proxy recorder and the browser collector) is milestone AL22 of the account
limits plan, implemented against
[Account limits handoff](#account-limits-handoff).

As each milestone lands, the corresponding section here moves to
present-tense description, the Implementation Status table is updated, and
`## Implementation` and `## Key Integration Tests` sections are added.
