---
title: Per-Org Confidential Databases & On-Prem Portability
status: Draft (architecture decision — evolving)
last_updated: 2026-10-07
related:
  - Organizations-and-Teams.md
  - Hosted-Tenant-Isolation.md
  - Platform-Login-and-Credential-Sync.md
  - Credential-Minting-and-Sync.md
  - Glossary.md
---

# Per-Org Confidential Databases & On-Prem Portability

Two goals, one architecture:

1. **Easy on-prem migration for orgs** — an org can lift its Agent Harbor
   deployment onto its own infrastructure with minimal friction.
2. **Operator-zero-knowledge confidential compute** — the platform operator
   cannot read an org's session content, credentials, metadata, or recordings,
   yet the org still gets rich search/analytics over them.

A **database per org, wrapped in a per-org TEE**, serves both at once.

## What this supersedes (current state)

- The hosted platform is **one shared PostgreSQL with org-keyed Row-Level
  Security (RLS)** (`Hosted-Tenant-Isolation.md`, `Organizations-and-Teams.md`).
- **RLS is access control, not encryption** — the DB operator/root can read every
  row; RLS only stops *tenants* from seeing each other at the query layer. So the
  shared model gives isolation but **not** operator-zero-knowledge.
- **On-prem deployment already exists** as a mode (single-tenant SQLite / Postgres;
  air-gapped/BYO-CA in `Credentials-Integration-Guide.md §6`), but there is **no
  clean path to lift an existing org *out* of the shared hosted DB** — its rows
  are interleaved across shared tables, so extraction is a lossy filter-export.

## Decision: database-per-org, TEE-wrapped

Each org's data lives in **its own database**, sealed and running **inside a
per-org TEE**. The enclave holds the org's keys, decrypts/indexes/queries *inside
attestation*, and the operator sees only sealed ciphertext + attested roll-ups.

- **Unit = organization** (matches today's `org_id` ownership). **Team stays a
  sub-scope inside the org DB** — a query filter, **never** a new isolation/RLS
  key (consistent with `Glossary.md`: "never treat `team_id` as an isolation key").
- Physical per-org isolation becomes the **primary** boundary; org-RLS demotes to
  **defense-in-depth** on whatever multi-org tables remain in the shared plane.

## The guiding principle: confidentiality follows data lineage

**Anything derived from an org's session content stays in that org's confidential
plane.** Only content-free, cross-org primitives — plus *attested aggregates* —
live in the shared plane.

### Confidential per-org plane (in the TEE)

Everything that is, or is derived from, session content:

- Sessions, tasks, and their event streams.
- Credentials / the vault (already blind-relay / zero-knowledge — the natural first mover).
- Session metadata (titles, status, timestamps, file context, …).
- AHR recordings (client-side-encrypted uploads; see `Credential-Minting-and-Sync.md` M25).
- **Session analytics, dashboards, activity timelines, usage detail, and all
  search indices** — these are *derived from* confidential session data, so they
  are confidential and run **inside the enclave** over decrypted data.

Search and analytics queries execute in-enclave; the operator never sees inputs or
intermediate results.

### Shared control plane (non-confidential) — minimum necessary

Only content-free cross-org primitives:

- Org/user registry + membership; authentication + request routing; marketplace
  catalog.
- **Billing + vendor product metrics via ATTESTED AGGREGATES.** Each org's enclave
  emits **signed, attested aggregate counters** (e.g. "org X consumed N units this
  period") to the control plane. The operator learns a *number*, never session
  content — **the enclave is the trusted meter.** Even vendor-wide product metrics
  are built by summing attested per-org aggregates, not by reading session data.

If a proposed cross-org feature needs *raw* per-org content, it does not belong in
the shared plane — it must be re-expressed as an attested aggregate or dropped.

## On-prem migration flow

Because each org is already a self-contained DB + enclave, migration is a lift,
not an extraction:

1. Snapshot the org's sealed DB.
2. Re-seal / re-key to the org's own HSM/TEE via an attestation handshake.
3. Hand it over; the org runs the **same single-tenant AH runtime** against its DB
   on its own infrastructure (on-prem is literally that runtime).
4. Executors re-point to the org's on-prem server; vault/credential sync (the
   blind relay, M21) continues unchanged.

No row-level export/filter; no risk of leaving a table behind.

## Tradeoffs / open questions

- **Scale & ops:** per-org DB/enclave provisioning, schema migrations run per-DB,
  monitoring, connection/resource management (one enclave per org, potentially
  thousands).
- **Tenant-as-connection-selector refactor:** the ~1300 `TenantContext` sites move
  from "RLS predicate" to "which org DB/connection" — potentially a cleaner model.
- **Cross-org features** go through attested aggregation; anything that truly needs
  raw cross-org data would break the model (none identified for *content*).
- **TEE specifics (to spec):** enclave tech (SGX / SEV-SNP / TDX), attestation
  chain, sealing-key custody, enclave lifecycle, the DB engine *inside* the enclave
  (sealed SQLite files? encrypted Postgres with in-enclave keys?), and the
  in-enclave search/index design.

## Phased adoption

1. **Vault/credentials first** — already blind-relay / ZK (M21 relay), so the
   smallest leap into per-org confidential storage.
2. **Session data + metadata** — move into the per-org DB.
3. **Analytics + search** — in-enclave index/query.
4. **Attested-aggregate billing meter** — the enclave→control-plane interface.
5. **On-prem lift-and-shift tooling** — snapshot + re-key + handover.

(Folds into `Credential-Automation.milestones.org` M25; this doc is the decision
record the milestones reference.)
