<!-- cspell:disable -->

# New questions (reconcile re051)

These are operator decisions that reports d071–d074 asked for. None of them is covered by an entry in
`questions/index.tsv`: I searched the index and every `Q-*.md` by document and by the decision asked. The
per-batch question files (`questions-d071.md`, `questions-d073.md`, `questions-d074.md`) are not in this
directory, so the options below come from the reports. Where a report gives only the recommended option, the
others are written as the plain alternatives, and the full list is in that batch's question file.
`questions-d072.md` was read in `~/spec-review-filing/d072/`.

## new:1 — Hard round limit for the agentic design campaign (d071 Q1, finding F5)

**Question.** The logo and website playbooks now stop on `Visual-Design-Iteration.md` § When to Stop, with a stall
rule, but the agentic `ah design` loop has no limit on rounds or cost. Should it get a hard round limit
(`--max-rounds`) as a backstop, or stop on judgment only?

**Options.** (1) A hard round or cost cap as a backstop (recommended). (2) Judgment only: the guide's stop
conditions, with no cap.

**Report (d071).** "`cc01db5a6a` | F5 | Logo and website playbooks and the two skills stop on
`Visual-Design-Iteration.md` § When to Stop, which gains a stall rule. The four "10/10" restatements are removed. |
Prompt text. The round and cost limit of the agentic loop is **Q1**; ledger." And: "**Q1 (F5):** should the
agentic design campaign have a hard round limit (`--max-rounds`), or stop on judgment only? Recommended: a cap as
a backstop." checks.json: "campaign.md deliberately has no round limit; --max-rounds/--score-threshold reach only
rigid loop".

## new:2 — Autonomy class when no operator-latency samples exist (d071 Q2, finding F23)

**Question.** The operator-latency classes in `ah-lib/roles/default-autonomy.md` are now total and checked in order,
but every run today has no latency samples, and no rule says which class applies then. Which autonomy class
applies when the latency is unknown?

**Options.** (1) Moderate (recommended). (2) Another fixed class, such as the most restrictive one (the full list
is in `questions-d071.md`).

**Report (d071).** "`3833384ddd` | F23 | Latency classes are total (Moderate = otherwise), checked in order, and
the timers are named. | **FM6** deliverable updated: classifier, and filling `operator_response_latency`, which
nothing sets today. The unknown case is **Q2**." And: "**Q2 (F23):** with no latency samples (every run today),
which autonomy class applies? Recommended: Moderate."

## new:3 — Does `:external_prereqs:` gate milestone admission? (d071 Q3, finding F27)

**Question.** FM9 now lists `Task-Details-Review-Sidebar.milestones.org#RS2` among its external prerequisites, but
`Milestones-Files.md` names only `:depends_on:` for gating. Does `:external_prereqs:` block admission, or is it
advisory?

**Options.** (1) No, it does not gate: `ah milestone check` warns (recommended). (2) Yes: admission waits for every
external prerequisite.

**Report (d071).** "`71627e9889` | F27 | FM9 lists `Task-Details-Review-Sidebar.milestones.org#RS2` among its
external prerequisites, and the plan's related specs name that spec. | The plan is the record. Whether
`:external_prereqs:` gates admission is **Q3**." And: "**Q3 (F27):** does `:external_prereqs:` gate admission?
Recommended: no; `ah milestone check` warns."

## new:4 — What reopening a milestone does to its dependents and its verification (d071 Q4, finding F28)

**Question.** `Task-Details-Review-Sidebar.md` § Reopen Milestone now sets the status to `in_progress`, but it does
not say what happens to milestones already admitted on the reopened one, or to its recorded verification. What
does a reopen do to both?

**Options.** (1) Notify the dependents; the reopened milestone's own verification returns to `pending`
(recommended). (2) Other handling of dependents (for example re-gating them) or of the evidence (for example
keeping it), as listed in `questions-d071.md`.

**Report (d071).** "`e398b66a6f` | F28 | Task-Details-Review-Sidebar § Reopen Milestone: `in_progress`, in both
layouts. FM5's reopen deliverable is corrected and gains a real-server test. | **FM5** (not built). Dependents and
evidence are **Q4**." And: "**Q4 (F28):** what does reopening a milestone do to its admitted dependents and its
recorded verification? Recommended: notify dependents; the reopened milestone's own verification returns to
`pending`."

## new:5 — Must separately built stackable-hooks shims cooperate in one process? (d072 Q1, finding F11)

**Question.** The nim-stackable-hooks README makes cooperation between independently built shims its primary
motivation, but nothing in the design or the code provides it: each image keeps its own registry and restores the
original bytes on uninstall. Should the framework promise cross-image cooperation (and get a design and a plan), or
should the README promise only chaining inside one shim?

**Options.** (1) Keep the promise and design it: a process-wide registry or patch-ownership protocol, `callReal`
across images, removal in any order; a ☐ Planned section in `architecture.md`, a reprobuild-pm milestone and a
two-image test (recommended). (2) Narrow the README to one registry; separately built shims must not hook the same
function.

**Report (d072, `questions-d072.md`).** "The README makes cross-shim cooperation its primary motivation, but
nothing in the design or the code provides it. Should the framework promise that (and get a design and a plan), or
should the README promise only chaining inside one shim?" … "**Recommendation.** Option 1." … "The provisional
record for the gap is drafted in `ledger-waiting.json` (bound reached). The spec edit waits for this answer."

## new:6 — Concurrent first consumers of a leased state (d073 Q1, finding F03)

**Question.** Consumers of a leased state hold only a shared in-use hold, and the record lock is never held across
provider calls, so nothing serializes two first consumers or stops one consumer from replacing a state another
holds. Should a consumer that needs to create, update or replace a leased state that another consumer holds fail,
wait, or get its own instance?

**Options.** (1) Serialize materialization under a per-record lock and refuse a conflicting change
(recommended). (2) Wait for the other holder. (3) Give the consumer its own instance.

**Report (d073).** "F03 | Shared holds do not serialize materialization | holds | medium | **new**; **Q1**." And:
"**Q1 (F03).** Should a consumer that needs to create, update or replace a leased state another consumer holds
fail, wait, or get its own instance? Recommended: serialize materialization under a per-record lock and refuse a
conflicting change."

## new:7 — Does a run-edge's command die with `repro`? (d073 Q2, finding F07)

**Question.** `Ephemeral-State-Leases.md` and `Named-Runnable-Edges.md` end a resource's liveness before the
workload that uses it, and the spec accepts that trade-off on purpose. Should a run-edge's command die with `repro`
(PDEATHSIG, a process-exit watch, a Job Object)?

**Options.** (1) Yes, bind the command's lifetime to `repro` on each platform (recommended). (2) No, keep the
documented trade-off.

**Report (d073).** "F07 | Resource liveness ends before the workload | holds (a deliberate trade-off in the spec)
| medium | **new**; **Q2**." And: "**Q2 (F07).** Should a run-edge's command die with `repro` (PDEATHSIG, a
process-exit watch, a Job Object)? Recommended: yes."

## new:8 — Order of the certifying lock-update node (d073 Q3, finding F09)

**Question.** `Test-Certificates.md` orders the lock-update node only before test-command edges and takes the
before-run content id after it, so a non-test edge of the certified closure (a generator) can consume inputs from
before the refresh. Should the certifying lock-update node run before every edge of the certified closures?

**Options.** (1) Yes, before all of them (recommended). (2) Keep test-command edges only, and state the exposure.

**Report (d073).** "F09 | Lock refresh after inputs consumed | holds | medium | **new**; **Q3**." And: "**Q3
(F09).** Should the certifying lock-update node run before every edge of the certified closures? Recommended: yes,
all of them."

## new:9 — Provider used to clean up a leased record (d073 Q4, finding F11)

**Question.** `Ephemeral-State-Leases.md` §4.2 resolves one provider per typeId by freshness and binary presence,
and §3 records no configuration or compatibility identity, so cleanup can use a provider other than the one that
created the record. Should a record's own provider artifact come first and stay rooted while the record exists?

**Options.** (1) Yes (recommended). (2) No: keep freshness-based resolution and state the risk.

**Report (d073).** "F11 | Cleanup may substitute a provider | holds in part (schema change now caught by
`9552a167`) | medium | **new**; **Q4**." And: "**Q4 (F11).** Should a record's own provider artifact come first and
be rooted while the record exists? Recommended: yes."

## new:10 — Remote dev-session control API over plain HTTP (d073 Q5, finding F17)

**Question.** `Development-Environments-And-Control-API.md` lets the control API listen on a non-loopback host over
plain `http://`, with one bearer token per session as the only protection. Should remote mode over plain HTTP be
removed (reach it through an SSH tunnel) or require TLS?

**Options.** (1) Remove it; use an SSH tunnel (recommended). (2) Require TLS.

**Report (d073).** "F17 | Plaintext remote bearer token | holds in part (task routes not built yet) | medium |
**new**; **Q5**." And: "**Q5 (F17).** Should a remote dev-session control API over plain HTTP be removed (SSH
tunnel) or require TLS? Recommended: remove it."

## new:11 — Fail-first evidence for the class-initialisation rule (d074 Q1, finding #15)

**Question.** The class-initialisation state rule landed on recorder `agents` without the fail-first row that
`MCR-Learned-Race-Knowledge.md` §10a.11.6 requires, because no `ClassInitStress` replay reaches the burst. Should
the LqStress A/B be accepted as the fail-first evidence, should the dedicated row be required, or should the rule
be reverted?

**Options.** (1) Accept the LqStress A/B as the fail-first evidence (recommended; wording drafted in
`questions-d074.md`). (2) Require the dedicated fail-first row. (3) Revert the rule.

**Report (d074).** "`3f81b321` | Learned Race Knowledge: status line and §10a.11 heading match the recorder | #15 |
**Code already matches** (`coreclr_class_init_rule.nim` on agents, `df89731de`). The unmet fail-first row is Q1 and
the existing `_dl_fixup` issue." And: "**Q1 (#15):** … Should the LqStress A/B be accepted as the fail-first
evidence (recommended; wording drafted), should the dedicated row be required, or should the rule be reverted?"
