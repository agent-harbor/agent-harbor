# Iterative Planning — Risk Register

This document enumerates the risks the iterative-planning implementation
must address as it lands across IP-M1 through IP-M14, and records the
specific mitigation each milestone owns. Risks listed here are those
that the design must answer for; routine engineering risks (build
failures, dependency churn, CI flakiness) are out of scope.

Each entry names the risk, describes the failure mode, lists the
mitigation, and points at the milestone that owns the mitigation. The
companion documents are
[`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org)
(the milestone plan),
[`Iterative-Planning-Decisions.md`](Iterative-Planning-Decisions.md)
(the design decisions this risk register assumes), and
[`../../ah-lib/guides/Iterative-Planning-Pattern.md`](../../ah-lib/guides/Iterative-Planning-Pattern.md)
(the design rationale behind the mitigations).

## R1. Reviewer hallucination

**Failure mode.** A structural or technical reviewer reports a finding
that cites a line, symbol, or file that does not exist — or cites a
real location but misreads what is at it. If the orchestrator
propagates the finding verbatim, the resulting "fix" introduces a
defect (incorrect line number, wrong symbol name, fabricated rule
quotation) into the milestone file, and a downstream implementer reads
the milestone, follows the citation, and finds either nothing or
something different.

**Mitigation.** **Trust-but-verify** discipline implemented in IP-M9.
The Loop Driver exposes a `verify_claim(citation)` primitive that the
orchestrator calls before propagating any load-bearing factual claim
from a reviewer report. The orchestrator compares the reviewer's
quoted content against the actual file content at the cited location
and records its decision (accepted / rejected with reasoning) in the
iteration log. Rejected findings appear in the log alongside the
ground-truth evidence so a future reviewer sees the reasoning instead
of re-litigating it.

**Owner.** IP-M9 (Fix application with trust-but-verify discipline).

## R2. Planner overconfidence

**Failure mode.** The drafting agent commits load-bearing claims to
the milestone file from its own prior knowledge of the codebase
rather than from the discovery inventory. Prior-knowledge claims
decay: file paths move, line numbers shift, signatures change. The
result is a draft that reads fluently but cites stale facts the
reviewers must then catch — or fail to catch, leaving the milestone
file to mislead an implementer weeks later.

**Mitigation.** Three layers, each owned by a separate milestone:
**discovery-first** (IP-M6 dispatches a discovery sub-agent before
the draft, producing an inventory the drafter is instructed to draw
from); **parallel review** (IP-M7 dispatches a structural and a
technical reviewer on every iteration, so a fabricated claim has two
adversarial readers to clear); **trust-but-verify** (IP-M9 forces the
orchestrator to confirm reviewer claims against ground truth before
acting on them — which also catches the case where the reviewer
misses a planner hallucination but a re-read of the cited content
exposes it). The combination is intentional: any one of the three by
itself is insufficient, but together they catch the vast majority of
overconfidence-driven defects.

**Owner.** IP-M6 (discovery dispatch), IP-M7 (parallel review
dispatch), IP-M9 (trust-but-verify).

## R3. Loop non-termination

**Failure mode.** The iterative loop fails to converge: reviewers
keep finding the same class of issue iteration after iteration, the
orchestrator keeps applying fixes, and the session burns sub-agent
dispatches without producing a clean milestone file. Without a stop
condition, the loop runs until manual intervention or a global
timeout, at which point the user has paid for dozens of iterations
and may not have a usable artifact.

**Mitigation.** **Three explicit stop conditions** implemented in
IP-M8: (1) **Clean** — both reviewers report `CLEAN` on the same
iteration; the loop exits with code 0. (2) **Cap** — the iteration
counter reaches `--max-iterations` (default 5 in `auto` mode); the
loop exits with code 2, appending unresolved findings as a "Known
issues" section to the milestone file. (3) **Repeated finding** —
the same identity-hashed finding appears two iterations in a row
from the same reviewer; the loop records the contested decision and
exits with code 2. The orchestrator additionally runs a final
review-only pass after the last fix (unless `--no-final-review` is
given) so the loop never terminates on an unverified post-fix state.

**Owner.** IP-M8 (Stop conditions + final review pass).

## R4. Iteration-log race conditions

**Failure mode.** The iteration log is written incrementally as the
loop progresses. A crash, a kill -9, or a host shutdown mid-write
can leave the log file truncated or corrupted, losing the audit
trail of every prior iteration in the session. Resume becomes
impossible; post-mortem analysis loses its primary evidence.

**Mitigation.** **Atomic write** via a temp-file + rename pattern,
owned by IP-M10. Every iteration-log append is staged into a temp
file in the same directory as the log, the temp file is fsynced,
and the temp file is renamed onto the final log path. Because
rename is atomic on local filesystems (POSIX guarantee on the same
filesystem; equivalent guarantees on Windows via `MoveFileExW` with
the replace-existing flag), a crash mid-write leaves the previous
log file untouched — the new partial content is not visible on the
final path. The verification test
`test_iteration_log_atomic_write` exercises this by simulating a
kill between temp-write and rename and confirming the existing log
is unchanged.

**Owner.** IP-M10 (Iteration log + Known issues persistence).

## R5. Sub-agent dispatch failure handling

**Failure mode.** A sub-session creation request fails: the LLM
provider returns a 5xx, the REST backend rejects the sub-session
shape, the network drops, or the provider's auth token expires
mid-session. If the orchestrator treats every sub-agent failure the
same way, two bad outcomes are possible: a transient discovery
failure aborts the whole session unnecessarily (the user has to
restart from scratch), or a fatal review failure is silently
swallowed and the loop continues against incomplete review state.

**Mitigation.** **Phase-aware failure semantics** implemented in
IP-M6. Sub-session failures during **critical phases** (discovery,
draft) fail the whole task with exit code 3; the partial milestone
file is retained so the user can inspect what was produced, but the
session does not continue against incomplete ground truth. Failures
during a **single review iteration** are reported on the event
stream but do not fail the task — the orchestrator decides whether
to retry the failed review, continue with the surviving reviewer's
report, or exit. The distinction is documented in IP-M6's
`test_loop_driver_critical_phase_failure_fails_task` verification
test. The exit-code mapping (`3` for sub-agent dispatch failure) is
locked at the spec level in
[`Iterative-Planning.md`](Iterative-Planning.md) under "Exit codes",
so all three frontends (CLI, TUI, WebUI) report consistently.

**Owner.** IP-M6 (Loop-Driver iterative-planning mode dispatcher).

## Cross-references

- [`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org)
  — the milestone plan whose IP-M6, IP-M8, IP-M9, and IP-M10
  milestones own the mitigations listed here
- [`Iterative-Planning-Decisions.md`](Iterative-Planning-Decisions.md)
  — the design decisions these mitigations assume (notably D1 on
  mode placement, D3 on log persistence, and D7 on the
  `taskExecutor.mode` shape)
- [`Iterative-Planning.md`](Iterative-Planning.md) — the user-facing
  spec where the exit-code mapping and `--no-final-review` flag are
  documented
- [`../../ah-lib/guides/Iterative-Planning-Pattern.md`](../../ah-lib/guides/Iterative-Planning-Pattern.md)
  — the design rationale behind discovery-first, two-reviewer
  parallel review, and trust-but-verify
