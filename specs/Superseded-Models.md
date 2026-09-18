<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Superseded Models — authoritative index
status: living index

---

# Purpose

Older specs and milestone plans still contain design decisions that **later
architecture review has retired**. They are kept for history, but an engineer
(or agent) reading them must not implement the retired model. This is the
**one place** that records, per model, what is superseded and what the
authoritative source is — so the current and legacy models never coexist as
apparently-authoritative instructions.

A spec that still describes a superseded model MUST carry a banner pointing
here. When you supersede a model, add a row below in the same change.

# Index

| #   | Superseded model                                                                                                                           | Where it still appears                                                         | Authoritative replacement                                                                                                                                                                                                                                                                     |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | **Authoritative tenant from a JWT claim** — extract `tenant_id` from the JWT and use it as the acting tenant.                              | `Multi-Tenant-Access-Point.plan.org` (TenantMiddleware, JWT-tenant milestones) | The browser session identifies the **user**; the acting `org_id` comes from the request and is **checked against `org_members` every request** — never trusted from a client JWT claim. `Durable-Execution-State-and-HA.md` (identity model); platform front-door/identity spec.              |
| 2   | **Executors bound to a single tenant** ("workers remain single-tenant").                                                                   | `Multi-Tenant-Access-Point.plan.org` (Introduction)                            | **One executor may serve multiple teams**; executor _connections_ are owned by executor gateways (sharded by `executor_id`) and bridged to per-session workflows by a durable command queue. `Durable-Execution-State-and-HA.md` §4.                                                          |
| 3   | **Long-lived in-memory team-actor ownership / `PostgresShardCoordinator` at launch.**                                                      | early HA drafts                                                                | First release uses **DB-claimed workflows + optimistic concurrency**; only executor _connections_ have gateway ownership. Team-actor ownership is deferred (durable milestones **M11**) until load justifies it. The `shard_id`/`cell_id` keys stay so it can be added without an API change. |
| 4   | **`running\|terminated`-only instance lifecycle** for all instances.                                                                       | early lease drafts                                                             | Leases carry a `lease_kind`: a `managed_executor_host` supports `running ⇄ stopped` (`desired=stopped`) + `terminated`; a `session_instance` is `running→terminated` only. `Durable-Execution-State-and-HA.md` §1–§2.                                                                         |
| 5   | **Independent salvage/reattach windows** (90s reconciler salvage vs 120s presence reattach).                                               | early HA + enrollment drafts                                                   | One **canonical executor-liveness policy**; the reconciler `salvage_window` MUST be ≥ the presence `reattach_window`. `Durable-Execution-State-and-HA.md` §6.                                                                                                                                 |
| 6   | **`admin` / `operator` / `viewer` role triple.**                                                                                           | platform UI/milestone sections                                                 | Canonical roles `owner` / `billing_admin` / `operator` / `viewer`; authorization derives from one permissions matrix, not role-string checks. `Platform-Commercial.md` § Roles.                                                                                                               |
| 7   | **Runtime `whsec_test_*` webhook-verification bypass** + platform exposing a Stripe webhook endpoint + plain-header projection forwarding. | platform billing milestone M6 (historical wording)                             | `ah-billing` is the **sole** public Stripe consumer with always-on HMAC; the test path is a compile-feature/DI; projection delivery is authenticated/signed + replay-protected via `billing_projection_inbox`. `Platform-Commercial.md` § Webhook Events.                                     |
| 8   | **Instant organization deletion** ("data removed").                                                                                        | platform M13 (historical)                                                      | Deletion is a durable **saga** (drain → confirm executor termination → close billing → retain evidence → purge) started as a job; completion is reported only after the saga finishes. `Platform-Commercial.md` § Organization deletion.                                                      |
| 9   | **Cross-registrable-domain authenticated alias** (`.dev` holds its own session via an SSO handshake).                                      | early front-door drafts                                                        | `agent-harbor.com` is the **sole** authenticated origin; `.dev`/`www` are `308` redirects that never hold a session. `Platform-Hosted-Front-Door-and-Identity.md`.                                                                                                                            |
| 10  | **`import('@agent-harbor/platform/...').catch()` as the build seam.**                                                                      | early Feature-Slots wording                                                    | An always-present `@agent-harbor/platform-contract` package, bundler-aliased to stubs or the commercial package; CI builds with the submodule present and absent. `Platform-Commercial.md` § Architectural Separation.                                                                        |

# Cross-links

- [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md)
- [Multi-Tenant-Access-Point.plan.org](../milestones/Multi-Tenant-Access-Point.plan.org) (carries the banner for #1, #2)
