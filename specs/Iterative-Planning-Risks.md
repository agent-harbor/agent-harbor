# Iterative Planning — Risk Register

This document enumerates the risks the iterative-planning design must
answer for, and records the mitigation each part of it owns. Risks
listed here are those of the design; routine engineering risks (build
failures, dependency churn, CI flakiness) are out of scope.

`ah plan new` is a prompt generator driving a single agent invocation
([`Iterative-Planning.md`](Iterative-Planning.md) § "Loop Driver
dispatch"), so its mitigations are owned by the outer-agent prompt,
[`ah-lib/workflows/iterative-planning/outer-agent.md`](../ah-lib/workflows/iterative-planning/outer-agent.md),
and enforced by the agent following it. `ah plan refine` runs the shared
agentic campaign runtime, which owns the mitigations a bounded,
resumable run needs. Each entry names the risk, describes the failure
mode, lists the mitigation, and points at its owner. The companion
documents are [`Iterative-Planning.md`](Iterative-Planning.md) (the
user-facing contract),
[`Iterative-Planning-Decisions.md`](Iterative-Planning-Decisions.md)
(the design decisions this register assumes), and
[`../ah-lib/guides/Iterative-Planning-Pattern.md`](../ah-lib/guides/Iterative-Planning-Pattern.md)
(the design rationale behind the mitigations).

## R1. Reviewer hallucination

**Failure mode.** A structural or technical reviewer reports a finding
that cites a line, symbol, or file that does not exist — or cites a
real location but misreads what is at it. If the planning agent
propagates the finding verbatim, the resulting "fix" introduces a
defect (incorrect line number, wrong symbol name, fabricated rule
quotation) into the milestone file, and a downstream implementer reads
the milestone, follows the citation, and finds either nothing or
something different.

**Mitigation.** **Trust-but-verify.** Before applying a technical
finding, the agent reads the cited location with its own Read tool and
compares it with the reviewer's quote; a finding the ground truth does
not support is not applied, and the disagreement and its evidence go
into the iteration log, so a later reviewer sees the reasoning instead
of re-litigating it.

**Owner.** The outer-agent prompt: principle 4 ("Trust but verify")
and Phase D, step 3.

## R2. Planner overconfidence

**Failure mode.** The drafting agent commits load-bearing claims to
the milestone file from its own prior knowledge of the codebase
rather than from the discovery inventory. Prior-knowledge claims
decay: file paths move, line numbers shift, signatures change. The
result is a draft that reads fluently but cites stale facts the
reviewers must then catch — or fail to catch, leaving the milestone
file to mislead an implementer weeks later.

**Mitigation.** Three layers: **discovery-first** (Phase A always runs
and produces a written inventory the draft must draw from);
**parallel review** (Phase C dispatches a structural and a technical
reviewer on every iteration, independently, so a fabricated claim has
two adversarial readers to clear); **trust-but-verify** (R1, which also
catches the case where the reviewer misses a planner hallucination but
a re-read of the cited content exposes it). Any one of the three by
itself is insufficient; together they catch most overconfidence-driven
defects.

**Owner.** The outer-agent prompt: Phases A, B and C, and principle 4.

## R3. Loop non-termination

**Failure mode.** The review loop fails to converge: reviewers keep
finding the same class of issue iteration after iteration, the agent
keeps applying fixes, and the session burns sub-agent dispatches
without producing a clean milestone file.

**Mitigation.** **Stop conditions in the prompt**, and **a count when
the user wants a bound.** Under `--iterations auto` the agent stops
when both reviewers report no findings, when the same unresolved
finding comes back two iterations in a row (it records its decision on
it as a known issue), or when it judges that another round would not
improve the file; `auto` has no iteration cap by decision
([`Iterative-Planning.md`](Iterative-Planning.md) § "Flags"). A user who
needs a hard bound passes `--iterations N` (exactly N review-and-fix
cycles) or runs `ah plan refine --rounds N`. In every mode the agent
runs a final review-only pass after the last fix unless
`--no-final-review` is given (Phase E), and whatever is still
unresolved is appended to the milestone file's "Known issues" section.
Non-convergence is therefore visible in the file and the session's
summary; it is not an exit code (`ah plan`'s exit codes cover input,
dispatch and output-path errors only).

**Owner.** The outer-agent prompt: principle 6 ("Stop when reviewers
agree, or when further review won't help") and Phase E; the
`--iterations` and `--no-final-review` flags of `ah plan`; the campaign
runtime's round cap for `ah plan refine`.

## R4. Losing the iteration record to a crash

**Failure mode.** A crash, a kill, or a host shutdown mid-session loses
the account of how the plan got to its current state: which findings
were applied, which were rejected and why.

**Mitigation.** The milestone file is the durable artifact: the agent
edits it in place, so a crash leaves the last applied state on disk.
The iteration log is the agent's own journal, written next to the file
at the session's end (`<output>.iteration-log.md`); a session that dies
before then has no log, and is re-run. A plan that needs a record which
survives a crash is driven with `ah plan refine`, whose campaign ledger
is durable and resumable.

**Owner.** The outer-agent prompt ("Iteration log"); the campaign
runtime's ledger for `ah plan refine`.

## R5. Sub-agent dispatch failure handling

**Failure mode.** A reviewer or discovery sub-agent fails: the LLM
provider returns a 5xx, the network drops, or the provider's auth token
expires mid-session. If every failure is treated the same way, two bad
outcomes are possible: a transient review failure aborts the whole
session unnecessarily, or a failed review is silently skipped and the
file is reported clean on incomplete review state.

**Mitigation.** A failure to start the planning task itself (the
provider is unreachable, or the daemon rejects the task request) makes
`ah plan` exit with code `3` ([`Iterative-Planning.md`](Iterative-Planning.md)
§ "Exit codes"). A sub-agent failure inside the session is the agent's
to handle: it retries the dispatch, or continues with the surviving
reviewer's report, and records the failure in the iteration log. A
review round with a failed reviewer is never counted as a clean round,
and a plan whose discovery or draft could not complete is not reported
as done.

**Owner.** `ah plan`'s exit codes; the outer-agent prompt (Phases A–E
and the iteration log).

## Cross-references

- [`Iterative-Planning.md`](Iterative-Planning.md) — the user-facing
  contract: flags, exit codes, and the dispatch of `new` and `refine`
- [`ah-lib/workflows/iterative-planning/outer-agent.md`](../ah-lib/workflows/iterative-planning/outer-agent.md)
  — the prompt that owns most mitigations listed here
- [`Iterative-Planning-Decisions.md`](Iterative-Planning-Decisions.md)
  — the design decisions these mitigations assume
- [`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org)
  — the milestone plan
- [`../ah-lib/guides/Iterative-Planning-Pattern.md`](../ah-lib/guides/Iterative-Planning-Pattern.md)
  — the design rationale behind discovery-first, two-reviewer
  parallel review, and trust-but-verify
