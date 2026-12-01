<!-- cspell:disable -->

# Report: batch z4ap10 (agent-harbor/platform), 2026-11-29

STAGE A DONE · STAGE B DONE · STAGE C DONE (nothing to file) · STAGE D DONE (nothing to confirm) · STAGE E DONE (no spec change) · STAGE F DONE

## Where things are

- **Repositories and visibility:**
  - Documents: `specs/Platform-Architecture-Map.md` and `specs/Review-Methodology.md` are in `agent-harbor/platform`, which keeps its records in its own `issues/` on `agents` as Markdown records. `specs/Glossary.md` is in `agent-harbor/agent-harbor`, which keeps `issues/*.org` on `agents`.
  - Visibility: `gh repo view` reports both repositories as INTERNAL, with permission ADMIN.
- **Clones:** fresh clones are in `work/platform` and `work/agent-harbor`.
  - Both use `--filter=blob:none` with full history; `is-shallow-repository` prints `false`. agent-harbor is a sparse checkout of `specs`, `issues` and `guides`.
  - Platform `agents` is at `48c7ebd` and agent-harbor `agents` at `8b3c12e154`. These are exactly the bundle's commits, so the quotes were read at mainline head.
- **Bound:** it was already full at the start.
  - Platform has 7 `provisional` and 3 `provisional (awaiting decision)` records.
  - agent-harbor has 10 `provisional` and 1 `provisional (awaiting decision)`.
  - As it turned out, no finding needed a place.
- **Duplicates and overlaps:**
  - I searched open `issues/` in both trackers with grep, by term per finding, and read the related records. Earlier batch `ahp-b4` reviewed this same cluster and filed two platform records, each with a spec amendment:
    - the Executor-row alias, amended at `68efb7c`;
    - the seam-bundle composition, amended at `a57c071`.
  - None of the ten findings duplicates them. F2 and F5 touch them, but on different points.
  - Sibling ledgers (`~/spec-review-filing/*/ledger-waiting.json`) hold no entry for these documents. Sibling batch y4ap9 has one unpushed local commit, `c53f461` (the reservation record), which is not related.
- **Pushes and commits:** none. No record, spec or commit was made, so nothing is pending.

## pending push to agents

None. No commit was made in either repository.

## Counts

|                                     |                                                                                                  |
| ----------------------------------- | ------------------------------------------------------------------------------------------------ |
| Findings checked                    | 10 (all of `file_first`), by two independent checkers, five each                                 |
| Held as written                     | 0                                                                                                |
| Held in part                        | 3: F1, F5, F6. All three are below the bar (low)                                                 |
| Rejected                            | 7: six `already specified: reviewer miss` (F2, F3, F4, F7, F8, F9) and one `does not hold` (F10) |
| `already specified: spec lags code` | 0                                                                                                |
| Duplicates                          | 0                                                                                                |
| Filed as provisional                | 0 (nothing cleared the bar; the bound was full in any case)                                      |
| Moved to open                       | 0                                                                                                |
| Specs changed                       | 0                                                                                                |
| Plans filed                         | 0                                                                                                |
| Waiting in the ledger               | 0 (`ledger-waiting.json` is empty: nothing passed the bar)                                       |
| Precision (held ÷ checked)          | 0/10 held as written; 3/10 including held in part; 0/10 cleared the bar                          |

The verdicts are in `checks.json`. The checkers' raw answers, with every quote, are in `checks/chk1.json` and `checks/chk2.json`. Before recording the verdicts, I hand-checked each decisive defeater at head with `grep`. All were present:

- ECP:316, "single `(tenant, principal, executor session)`";
- Platform-Threat-Model:407, "table that nobody registers is not caught at boot";
- Platform-Threat-Model:177, boot refusal over the live catalog;
- Platform-Commercial:2244, "segment opens only at the accepted `executor_ready`";
- Agent-Session-Supervision:355, "monotonic session execution epoch";
- Organizations-and-Teams:132, "membership **in addition to** any org-context grant";
- Review-Methodology:46 (lens 2);
- Glossary:28, "`interrupted` end only the execution";
- Glossary:840, "the organization (`tenant_id`) stays".

## Per finding

| #   | Claimed | Finding                                                      | Verdict                                       | Why                                                                                                                                                                                                                                                                                                                                                 |
| --- | ------- | ------------------------------------------------------------ | --------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| F1  | HIGH    | Glossary `org_id` vs Map `tenant_id` as the canonical column | holds in part (contradiction, low, below bar) | The texts do disagree: Glossary rule 14 and the Organization entry say `org_id`, while Map §5 makes `tenant_id` canonical with `org_id` as the alias. But both declare the values identical, and RLS keys on a declared `scope_column`, so nothing becomes incompatible. The checker also found the Glossary contradicting itself in the Team notes |
| F2  | HIGH    | Revocation semantics for machine credentials                 | already specified: reviewer miss              | ECP §1.2 (epoch contract, per-call `authorize_principal`, fail-closed reads) and §2.2 (tenant-scoped kill index, 120 s). The rest is a recorded open decision (Executor-Enrollment §3.4.1)                                                                                                                                                          |
| F3  | HIGH    | Terminality conflates execution and session                  | already specified: reviewer miss              | The Glossary "Terminal Status" entry makes the split itself. Agent-Session-Supervision §3 defines the execution epoch                                                                                                                                                                                                                               |
| F4  | HIGH    | Scope registry has no enforcement or migration behaviour     | already specified: reviewer miss              | Threat-Model §4 AC-1/AC-2 and §6. The unregistered-table hole is recorded there, with a CI guardrail and a scheduled catalog scan                                                                                                                                                                                                                   |
| F5  | HIGH    | Integration review closes with `blocked` edges               | holds in part (gap, low, below bar)           | Holds: nothing says what becomes of a `blocked` edge. Does not hold: the inventory has an independent source (primer seams), and the document is a review process, not a release gate                                                                                                                                                               |
| F6  | MEDIUM  | Policy change vs in-flight LLM request                       | holds in part (gap, low, below bar)           | Only the mid-stream cut-off is unspecified. Per-request egress authorization (LLM-Request-Capture) settles decision validity and retries                                                                                                                                                                                                            |
| F7  | MEDIUM  | NULL `team_id` access ambiguous                              | already specified: reviewer miss              | Organizations-and-Teams "Membership and Access" and the list predicate. Teams are still planned                                                                                                                                                                                                                                                     |
| F8  | MEDIUM  | Resource-release state machine missing                       | already specified: reviewer miss              | Agent-Session-Supervision §2.1–§3; Task-Resource-Management §3–§8.2                                                                                                                                                                                                                                                                                 |
| F9  | MEDIUM  | `executor_ready` lacks a billing-interval contract           | already specified: reviewer miss              | Platform-Commercial state machine, `managed_executor_billing_segments`, grain-keyed accruals; ECP §8.2                                                                                                                                                                                                                                              |
| F10 | MEDIUM  | Milestone completion not tied to evidence                    | does not hold                                 | Review lens 2 and Map §3 already require the cross-check. The proposed evidence ledger is a different mechanism, not a defect of a review-process document                                                                                                                                                                                          |

## Proposed corrections (below the bar; not made, for whoever owns each document)

Stage E only covers findings that are `open`, so none of these was edited.

**platform `specs/Platform-Architecture-Map.md`**

1. §5, row "Tenant / Org" (F1): make `org_id` the canonical column, and list `tenant_id` (ECP tables) and `tenants.id` as aliases. This matches agent-harbor `Glossary.md` rule 14.
   - DRY: the Glossary owns the naming rule, so the row should point to it rather than restate a different one.
   - Gap left: ECP §1.1–§1.6 DDL uses `tenant_id` normatively for unimplemented tables. Renaming them is the owner's call, and would need its own record or milestone.
2. §2, "Residency-aware LLM routing" (F6), or better its owner ECP §6: state whether narrowing `allowed_llm_regions` terminates a request that is already streaming. This needs the owner's choice.

**platform `specs/Review-Methodology.md`**

3. §3 step 4 / §5 (F5): say what a `blocked` edge becomes, for example listed as unresolved in the consolidated triage and carried into the next round's inventory. This needs the owner's choice.

**agent-harbor `specs/Glossary.md`**

4. "Team", Notes (F1, found by the checker): "the organization (`tenant_id`) stays the RLS key" contradicts the same file's rule 14 and its "Tenant" entry (RLS `org_id = current_org_id()`). It should read `org_id`. I am confident of this one, but it is below the bar and not an open finding.
5. "Task Orchestration", "Session" (checker aside, not part of any finding): "A single agent execution" is stale against the resumable-session model in "Terminal Status". It needs rewording to the session-with-several-executions model. The exact wording belongs to the Glossary's owner.

## What only a live run or an operator decision can settle

- **Operator decision:** whether a comparison-demonstrated but low contradiction, like F1, should be filed `open` and edited, as the brief's Stage D reads, or listed as a correction, as `check.md` and `campaign.md` say. I followed the guides. Friction note 3.
- **Owner decisions:** corrections 2 and 3 above, and whether ECP's `tenant_id` DDL is renamed (correction 1).
- **Live runs:** none needed; no finding rests on running software.

## Other observations

- **The cluster itself:** it bundles an index (the Map), a glossary and a process document without the specs they route to. Seven of ten findings fault the index for omitting what its owners specify. Friction note 4 proposes dropping such clusters from design review, or bundling them with their owners.
- **Disclosure:**
  - No `ah ask`, no browser review, no build or test.
  - The only network use was `git clone`, `gh repo view` and on-demand blob fetches.
  - The checkers' working copies are removed with `git worktree remove`. The empty directories `work/chk1` and `work/chk2` remain. The clones in `work/` are left for the manager.
- Friction notes are in `friction-notes-z4ap10.md` (5 entries).
