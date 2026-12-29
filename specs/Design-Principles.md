---
title: Agent Harbor Design Principles
status: Approved
last_updated: 2026-12-23
approved_by: ['@zahary']
---

# Agent Harbor Design Principles

Canonical design principles for **Agent Harbor** (daemon, fleet hub, CLI, TUI,
WebUI, background process, sandboxing, credential vault, LLM proxy, and
`ah-lib` agent orchestration).

> **Approval Provenance:** First-hand developer approval means the developer's
> own direct confirmation in an untainted developer channel; an agent or
> manager relay does not constitute approval. Shared Principles 1–16 and 18
> (excluding Shared Principle 17's agentic credential-minting clause),
> Principle 5's input-digest and durable-ID expansion, `AH-P1`–`AH-P3`, and
> `Current Release Status` were approved on 2026-12-21 and confirmed first-hand
> on 2026-12-23 by `@zahary`; governed agentic credential minting under Shared
> Principle 17 and provenance-calibrated `REQ`/Principle-scoped specification
> approval were approved first-hand on 2026-12-23 by `@zahary`.

## Current Release Status

- **Stage:** **Pre-Release (`v0.6.x` pre-1.0 preview and live internal
  dogfooding)** — governed by **Shared Principle 15**.
- **Compatibility Posture Today:** Do not spend complexity budget maintaining
  backwards compatibility with older day-to-day development schemas or internal
  wire drafts, preserving rolling compatibility strictly where required for
  smooth, non-disruptive upgrades across live internal hosts (daemon,
  Fleet Hub HA, executors, and active agent sessions). Once Agent Harbor `1.0`
  is released to the general public, backwards compatibility becomes paramount
  with strict automated upgrade and rollback release gates.

## Relationship to Shared Design Principles and `ah-lib`

Agent Harbor follows the three-layer design-principles architecture defined in
[`metacraft-dev-guidelines/policies/design-principles.md`](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/design-principles.md):

1. **Owner Requirements (`<NS>-REQ<n>`):** Explicit outcomes and non-negotiable
   constraints stated or confirmed first-hand by the [developer](Glossary.md)
   in `Requirements.md` / governing specifications. Principles guide design;
   they never override or narrow an owner requirement.
2. **Agent Harbor Specifications and Product-Specific Principles (this document):**
   Subsystem specifications under `specs/` and the Agent Harbor principles in
   §2.
3. **Adopted Shared Design Principles (§1), informed by Online State-of-the-Art Research.**

How specifications themselves are written and maintained—token-efficient
semantic compression, verifiable truthfulness of specification and product
claims, pragmatic spec–implementation co-evolution, first-hand
requirement-scoped approval, and principle-driven autonomy ratcheting—is
defined in
[`ah-lib/guides/Spec-Driven-Development.md`](../ah-lib/guides/Spec-Driven-Development.md),
[`Spec-Writing.md`](Spec-Writing.md), and
[`Manager-Agent.md`](Manager-Agent.md#manager-decision-making-and-autonomy).

---

## 1. Adopted Shared Cross-Product Design Principles

Agent Harbor adopts Shared Principles **1–18** from
[`metacraft-dev-guidelines/policies/design-principles.md`](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/design-principles.md):

1. **Mandatory Online State-of-the-Art Research Before Design Decisions** —
   both human/agent spec authors and the Manager Agent's recommendation and
   auto-answer workflows research current industry state of the art online to
   inform non-trivial design choices (research informs engineering trade-offs
   within requirements and approved principles, never acts as an authority of
   its own, and queries carry generic technical questions only—never workspace
   code, names, paths, or private content).
2. **Correctness Is Not Optional** — tenant/org isolation, sandbox confinement,
   vault key commitment, migration lineage checks, and effect-claim
   idempotency are always active by construction.
3. **High Performance in the Default Path** — proxy streaming, prompt-cache
   prefix preservation, and terminal/event relays keep heavy diagnostic
   self-checks off the default runtime path.
4. **Broad Real-World Applicability** — sandboxes and agent wrappers run real
   developer toolchains and third-party coding agents at full speed and fail
   closed only at the exact point an unauthorized capability or policy violation
   is attempted.
5. **Contract and Proof Integrity, Input-Digest Binding, and Durable Published Content Identifiers** —
   explicit assurance requests (`--sandbox`, confinement profiles, `--verify`
   policy checks, `database-encryption = "required"`) fail closed naming the
   unmet guarantee rather than silently degrading; approvals, test certificates,
   and dependency pins bind to cryptographic digests of their effective inputs
   rather than mutable branch names or producer-asserted flags; published
   immutable recording and artifact content IDs remain resolvable across future
   digest upgrades; and audit, vault, and usage-billing records reject unknown
   fields, whereas live observational UI event streams (`SessionEvent` feeds
   negotiated via `knownEvents`) may skip unknown extension variants while
   remaining facts stay independently true.
6. **Audience-Adaptive Representation of Uncertainty** — REST/JSON contracts,
   `--json` CLI outputs, and `IN_AGENT_SHELL=1` agent environments expose exact
   epistemic states (`unknown`, `partial`, `stale`, `truncated`, `unmeasured`)
   so agents never reason over fabricated certainty, while the WebUI, TUI, and
   desktop tray/launcher interfaces remain calm, beautiful, and uncluttered via
   progressive disclosure (subtle indicators, tooltips, and detail popups).
7. **Point-of-Effect Authorization and Immediate Revocation Safety** — capability
   grants, Manager tokens, approval tokens, and org/team memberships are
   checked at the moment each effect executes; revocation halts further API,
   proxy, and credential effects immediately (while ordinary token renewal is
   continuity, and running-session disposition follows the governing session
   and tenancy specifications).
8. **Monotonic Layer Trust, Untainted Human Consent, and Asymmetric Dual-Control** —
   checked-in `.agents/` / `.ah-workspace/` and agent-writable workspace layers
   may only narrow permissions or contribute inert prompt text (never set
   active proxies, execute hooks on load, disable recording, or widen grants);
   approval surfaces enforce untainted human gestures
   ([`CLI/approvals.md`](CLI/approvals.md)); tightening security or
   pausing spend takes one authorized actor immediately while loosening
   security floors takes dual control or step-up authentication with notice.
9. **Witnessed Resource Lifetime and Bounded Footprint** — command supervision,
   executor capacity, cargo/build target sweeps, and screen/traffic archives
   hold leases until OS-witnessed process-tree exit (PID + start time), stream
   within bounded `O(cache)` memory with per-caller byte budgets, and delete
   only reconstructible cache artifacts under lock.
10. **Explicit Per-Product Threat Model and Secret-Handling Stance** — governed
    by [`Credential-Threat-Model.md`](Credential-Threat-Model.md),
    [`Hosted-Tenant-Isolation.md`](Hosted-Tenant-Isolation.md), and
    [`Outbound-Secret-Shielding.md`](Outbound-Secret-Shielding.md): secrets stay
    in the vault or out-of-process proxy/broker (`held-placeholder` / shielded
    placeholders), command allowlists match shielded placeholders rather than
    plaintext secrets, per-launch recorder sockets authenticate via inherited
    one-use secrets, and shareable `.ahr` / screen / log exports redact
    detected secrets at capture time.
11. **High-Density Multi-Agent Concurrency and Cooperative Host Throughput** —
    parallel `ah` sessions, isolated CoW/worktree checkouts, shared compilation
    caches, and daemon/recorder pools run side-by-side on the same host without
    colliding: content-addressed build artifacts stay path-independent while
    mutable daemon sockets, snapshot branches, databases, and locks are
    instance-scoped and heavy builds/tests coordinate host CPU, RAM, and disk
    admission via `runquota`.
12. **High Availability, Layered Redundancy, and Distributed Systems Defense in Depth** —
    Fleet Hub HA on PostgreSQL ([`Durable-Execution-State-and-HA.md`](Durable-Execution-State-and-HA.md)),
    LLM proxy pairs, and distributed executors use redundant replicas,
    epoch-fenced writers, durable idempotent effect claims (`outcome_unknown`
    reconciliation on external provider calls), and per-tenant blast-radius
    isolation.
13. **Subject-Scoped Erasable Personal Data Outside Immutable Audit Skeletons** —
    append-only audit, recording-index, and billing skeletons store opaque
    subject identifiers while personal attributes live in subject-scoped
    erasable or crypto-shredded sidecars.
14. **Single Contract Ownership, Pragmatic Spec–Implementation Co-Evolution, and Familiar Conventions** —
    canonical schemas own shared protocols once; specifications outrank
    milestone plans by default while implementation discoveries promptly refine
    revisable `Design` prose with evidence (escalating `<NS>-REQ<n>` changes for
    first-hand developer approval); interim slices advance only through states
    the specification already defines (`unknown`, aged observations, stateless
    fallbacks); and UX/CLI surfaces follow familiar ecosystem conventions.
15. **Release-Stage-Calibrated Compatibility, Escape-Safe Upgrades, and Verified Promotion** —
    during Agent Harbor's pre-1.0 preview stage (`Current Release Status`
    above), complexity budget is not spent maintaining compatibility with older
    day-to-day development builds except where rolling daemon, Fleet Hub, and
    executor compatibility is required for non-disruptive internal rolling
    upgrades; once `1.0` ships to the general public, automated release gates
    enforce user-paced upgrades (including skipped versions), escape-safe
    rollback paths, and pre-flight configuration/upgrade error guards, and
    every stable channel or live public documentation promotion requires
    passing verification across target platforms plus a retained rollback soak
    window.
16. **Stage-Calibrated Financial Risk, Agent-Operable Commercial Automation, and Direct Customer Tenancy** —
    end customers directly own their organizations and data (partners hold
    revocable delegation), and billing/entitlement schemas keep credit and
    grace rules configurable while defaulting at our current lean,
    agent-operated stage to prepaid entitlements and prompt metered-compute
    suspension on failed payment (actual pricing, spend commitments, and
    billing changes remain developer/operator decisions outside agent
    autonomy).
17. **Negotiated Access Conformance, Isolated Candidate Builds, and Automated Credential Runbooks** —
    Agent Harbor's own REST APIs, CLIs, and brokered tokens conform to
    [`Negotiated-Access-Standard.md`](Negotiated-Access-Standard.md) (`NAS`);
    evaluated and candidate builds execute isolated from host, landing-queue,
    signing, and writable-cache credentials even on internal development hosts;
    and operational secrets—including credentials minted autonomously under
    governed workflows—are sealed immediately into encrypted
    operator-accessible custody paired with automated and guided rotation
    runbooks (unsealed or unmanaged credential minting is forbidden).
18. **Claim-Exact Attribution for Third-Party Verification vs. First-Party Execution** —
    external attestations or provider-supplied metadata shown in inspection UIs
    are explicitly badged with who verified which exact claim, whereas
    executable plugins, sandbox TCB components, and Agent Harbor attestations
    require first-party verification.

---

## 2. Agent Harbor Product-Specific Principles

### AH-P1. Aligned Autonomy Ratcheting Through Design Principles

- **Design Objective:** Increase long-horizon agent autonomy and throughput
  without trading away alignment with the developer's intent or crossing
  explicit consent boundaries.
- **Principle:** Raw numerical autonomy sliders trade fewer interruptions
  against more unguided guessing. Adopting explicit **Requirements
  (`Requirements.md`, `<NS>-REQ<n>`)** and **Design Principles
  (`Design-Principles.md`)** ratchets autonomy _and_ alignment upward together:
  within the configured consent boundary—never covering security or sandbox
  loosening, credentials (minting, rotation, or provisioning), spending or
  billing, public publication, or requirement/principle approval—implementers
  and the
  Manager Agent resolve technical design questions automatically whenever
  approved principles (informed by online state-of-the-art research) settle
  them within existing requirements, pace answer deliveries so recipient
  sessions can react cleanly without notification pileups, and cluster
  recurring open questions into candidate principles for one-time developer
  adoption
  ([`Manager-Agent.md`](Manager-Agent.md#adopting-design-principles-to-increase-aligned-autonomy)).

### AH-P2. Wrapper Exit-Status Pass-Through

- **Design Objective:** Make `ah <agent>` launchers and `ah` execution shims
  transparent inside scripts, CI jobs, and supervisor loops.
- **Principle:** Once the wrapped agent or child command starts, the `ah`
  wrapper preserves its standard stream semantics and exits with the child's
  exact exit status (including signal termination), reporting recorder, proxy,
  or telemetry diagnostics out of band. Pre-launch validation, policy, or
  sandbox-setup refusals exit non-zero before launching the child.

### AH-P3. Reversible, Provenance-Tracked Autonomous Progress

- **Design Objective:** Keep multi-session campaigns moving when the developer
  is away while making every autonomous judgment easy to audit and undo.
- **Principle:** Every requirement or specification decision carries explicit
  provenance (`[origin:developer]` vs `[origin:agent]`), file/commit
  coordinates in the Manager Journal, and downstream session tracking so the
  developer can inspect, revise, or undo an autonomous step and redirect
  dependent work in one action
  ([`ah-lib/roles/default-autonomy.md`](../ah-lib/roles/default-autonomy.md)).
