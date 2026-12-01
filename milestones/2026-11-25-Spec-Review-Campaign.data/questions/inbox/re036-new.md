<!-- cspell:ignore Homeostate Homeostate's -->

# New questions (confirm-re036)

## new:1 — Homeostate dispatch: reconcile a lost response by `Idempotency-Key`, or keep `response_lost` final?

Project: codetracer-pm (`spec/Observability-Platform/Threat-Model.md` §6.5 C-DISPATCH-2, C-DISPATCH-5;
`spec/Observability-Platform/CodeTracer-Homeostate.md` §7.1, §9.1). Finding: cluster `cov-codetracer-specs-misc-s2`,
"Dispatch ensures at most one send per local attempt, not one remote task per incident and mode" (d011 F01).

**Question.** When Homeostate's dispatch to Agent Harbor loses its response, the spec marks the attempt
`response_lost`, final, and removes its trace copy, because "Agent Harbor cannot find a task by a client-supplied
key", which is no longer true now that Agent Harbor returns the original task for a retried `Idempotency-Key`.
Should Homeostate re-send under the same key to find the task, or keep the recorded trade-off and only fix the
stale reason and the trace-copy cleanup?

**Options.**

1. **Reconcile by key (the d011 proposal).** On a lost response, re-send the identical request under the same key
   until `ResendGiveUpSeconds`, and only then mark the row `response_lost`. Keep a `response_lost` row's trace and
   report directories until it is reconciled. Rewrite §9.1's confirmed retry and the Incidents page and CLI rows
   (§9, §14) to match. This needs Agent Harbor's retention window for a key to be stated.
2. **Keep the recorded trade-off.** `response_lost` stays final and an operator-confirmed retry may run a second
   autopsy. Correct only the stale reason in C-DISPATCH-2, and stop C-DISPATCH-5 removing the trace copy while a
   task that Harbor may have created could still be running.

**The report (d011, `reports/d011/report.md`, "Proposed amendments (not made)").**

> **F01, the outbox redesign.** Agent Harbor's `POST /api/v1/tasks` now returns the original task for a retried
> `Idempotency-Key` (agent-harbor `specs/REST-Service/API.md`, Admission; `handlers/tasks.rs`
> `idempotency_key_header`). Homeostate §7.1 still says "Agent Harbor offers no way to find a task by a
> client-supplied key" and sends the key "not relied on".
>
> - Proposal: on a lost response, re-send the identical request under the same key until `ResendGiveUpSeconds`,
>   and only then mark the row `response_lost`. Keep a `response_lost` row's trace and report directories until it
>   is reconciled (C-DISPATCH-5 removes them as soon as the row is final, while a task may run). Rewrite §9.1's
>   confirmed retry and the Incidents page and CLI rows (§9, §14) to match.
> - Not made: it touches six passages and a recorded trade-off, and Agent Harbor's retention window for a key is
>   not stated.

From `reports/d011/ledger-waiting.json` (F01): "The duplicate-task risk after a confirmed response_lost retry is a
known, accepted design choice, so that part is a decision rather than a gap."

What already landed: codetracer-pm `6af691c9` corrected R-DISPATCH-5 so that it states what it meets (one request
per attempt). The drafted provisional record for the stale reason and the trace-copy removal is in d011's
`ledger-waiting.json` and has not been filed.

I checked `questions/index.tsv` and every `Q-*.md` for `response_lost`, `Idempotency-Key` and dispatch. No question
covers this.
