<!-- cspell:ignore anothers -->

# New questions (confirm-re034, 2026-11-30)

Nine findings hold, have no applied decision, and the checking session said the ideal design needs the owner's choice. No question in `questions/index.tsv` covers any of them (searched by the decision asked). Each one is referenced in `resolutions.json` as `new:<n>`.

## new:1 — Trace-filter composition of value policies (codetracer-trace-format-spec)

When several filters' scope rules match, does a later rule that omits `value_patterns` keep the earlier rules' redaction patterns, or replace them? And may a later filter relax an earlier redaction without saying so explicitly?

- Options: (a) append: an omitted `value_patterns` keeps the earlier patterns, and relaxing is explicit (the report's proposal); (b) last rule wins (what the crate does today); (c) another rule the owner states. Each option also needs a decision on the crate's undocumented `inherit` value.
- Finding: ct-b2 F1, record `codetracer-trace-format-spec/issues/2026-11-29-a-later-filters-exec-only-rule-drops-an-earlier-filters-redaction-patterns.md` (open, 90a967a). Q-005 asks only where this record may live, not this design.
- Report (ct-b2, Stage E 1): "the composition rule for value policies (append versus replace, and whether a later filter may relax an earlier redaction without saying so). This is security-relevant. Proposed: an algorithm in §4/§5 under which an omitted `value_patterns` keeps the earlier matching rules' patterns and relaxing a redaction is explicit, with expected-result fixtures. It also needs a decision on the crate's undocumented `inherit` value."

## new:2 — Trace-filter classifier signature (codetracer-trace-format-spec + codetracer-pm)

§10 says the canonical classifier is `classify(path: string)`, but rules can select packages and code objects. Should §10 change to a scope descriptor (file, package, qualified code object) and cache decisions per code object, which drops the claim that the Nim signature is canonical?

- Options: (a) a scope descriptor, as the crate's `ScopeQuery` does, with §6 caching per code object where `obj` rules exist (the report's proposal); (b) keep `classify(path)` and narrow the selectors to what a path can decide.
- Finding: ct-b2 F2, record `codetracer-trace-format-spec/issues/2026-11-29-trace-filter-classify-takes-only-a-path-while-rules-select-packages-and-code-objects.md` (open, d83897e).
- Report (ct-b2, Stage E 2): "replace §10's `classify(path: string)` with a scope descriptor (file, package, qualified code object), as the crate's `ScopeQuery` already does. Say in §6 that decisions are cached per code object where `obj` rules exist. This also requires changing the §10 claim that the Nim signature is canonical and the TF-M3 plan's 'matches § 10 verbatim'. The private design copy (`codetracer-pm/spec/Recording-Backends/Trace-Filters.md`) must change with it."

## new:3 — Stack projection when a scope is skipped (codetracer-trace-format-spec)

When the filter skips a scope, where do calls and returns made through the skipped frame attach in the emitted call tree? How are they paired when an exception unwinds through a skipped frame?

- Options: (a) attach to the nearest traced ancestor; (b) emit an opaque placeholder frame for the skipped scope. Either option needs a pairing rule for unwinds through skipped frames.
- Finding: ct-b2 F3, record `codetracer-trace-format-spec/issues/2026-11-29-skipping-a-scope-does-not-say-where-calls-and-returns-across-the-skipped-frame-attach.md` (open, fc7fc3a).
- Report (ct-b2, Stage E 3): "pick a projection (nearest traced ancestor, or an opaque frame) and the pairing rule for unwinds through skipped frames."

## new:4 — JS recorder return and unwind events (codetracer-pm)

The JS recorder records a return when `return expr` is evaluated, so a `finally` that returns produces two returns. A frame left by an exception gets no return at all. Should exception unwinding become part of the MVP, and should the return be recorded only once the function has completed after `finally`?

- Options: (a) unwinding moves into the MVP, and completion-after-`finally` is done by a wrapper or by a rewrite; (b) unwinding stays Phase 2+ ("Optional due to altered stack traces and performance cost"), and only the completion-after-`finally` rule is fixed now.
- Finding: ct-b2 F4, record `codetracer-pm/issues/2026-11-29-js-recorder-records-two-returns-when-finally-returns-and-none-for-a-frame-an-exception-leaves.md` (open, 1159f5ff).
- Report (ct-b2, Stage E 4): "whether unwinding becomes part of the MVP. The spec calls it 'Optional due to altered stack traces and performance cost', which is an owner trade-off. The completion-after-`finally` rule is less contentious, but choosing its means (wrapper versus rewrite) is design work."

## new:5 — Shell wire-protocol producer ids (codetracer-pm)

Shell wire events (`TYPE key=value ...`) carry no producer, invocation or sequence field, so a background job's events land in another job's frame. Should the FD 3 protocol gain a producer id, and in what form?

- Options: (a) add a producer/invocation id (and sequence) to every event; (b) give each subshell a channel of its own; (c) keep the stream as it is and state that background jobs are not attributed.
- Finding: ct-b2 F7, record `codetracer-pm/issues/2026-11-29-shell-wire-events-name-no-producer-so-a-background-jobs-events-land-in-anothers-frame.md` (open, cfbbfa8c).
- Report (ct-b2, Stage E 5): "F7 / F8: shell wire protocol producer ids, and the session-end and drain policy." The checker measured `VAR name=a` (f's local) following a STEP on g's line, with no producer id on the events.

## new:6 — Shell recording session end and drain policy (codetracer-pm)

The recording ends at descriptor EOF, but background jobs keep the descriptor open and write after `EXIT`. What ends a shell recording, and what happens to events from jobs that outlive the script?

- Options: (a) end at the root script's exit, then drain late events for a bounded time or drop them; (b) wait for EOF (every holder closed), and stop claiming that EXIT is "the last event of the stream"; (c) close FD 3 in background jobs.
- Finding: ct-b2 F8, record `codetracer-pm/issues/2026-11-29-shell-recording-ends-at-descriptor-eof-and-background-jobs-write-after-exit.md` (open, d341fc0f).
- Report (ct-b2, Stage E 5, quoted under new:5), and the measurement: "The root exits at 90 ms, EOF arrives at 3050 ms (held by `sleep 3 &`), and three events follow `EXIT`."

## new:7 — Five-hour admission across the reset (agent-harbor)

Admission truncates a session's projected spend at the window reset, so sessions admitted near a reset can exhaust the next window, and nothing re-tests them there. Should carried-over sessions be charged to the next window, or paced, and should the MAS-AREQ2 measure also count windows with no new launch?

- Options: (a) charge each live session's projected spend beyond the reset to the next window; (b) pace carried sessions; (c) keep the rule and state the overshoot. Any option also has to decide whether MAS-AREQ2's measure is extended.
- Finding: d001 F01 (holds, medium), held in `reports/d001/ledger-waiting.json` (provisional bound reached); `crates/ah-credentials/src/admission.rs` (gate implemented).
- Report (d001, "Proposed amendments (not made: the ideal design is not settled enough for an agent to write)"): "F01 (Credentials-Management § Five-hour admission): charge each live session's projected spend beyond the reset to the next window, or pace carried sessions. Extend the MAS-AREQ2 measure to windows that have no new launch."

## new:8 — Policy-class plans over shared accounts (agent-harbor)

Each policy class's plan is computed and applied separately, so one class's selector can spend another class's protected holds on shared accounts. Should the classes be planned jointly, with every selector honouring every class's holds?

- Options: (a) plan the classes jointly over shared accounts, every selector honours every class's holds, and `reserve_plan` rows are keyed by class; (b) partition accounts between classes; (c) keep independent plans and state that holds protect only within a class.
- Finding: d001 F09 (holds, medium; design only), held in `reports/d001/ledger-waiting.json`.
- Report (d001, Proposed amendments, design not settled): "F09 (§ Placement, Policy classes): plan the policy classes jointly over shared accounts, have every selector honour every class's holds, and key `reserve_plan` rows by class."

## new:9 — Scope of `os=` / `role:` recipient selectors (agent-harbor ah-lib)

Cross-agent message selectors (`os=`, `role:`) resolve across the whole organization, and they can reach revoked targets. Should they resolve only within the sender's workspace or campaign, and what happens when a selector matches more than one recipient?

- Options: (a) resolve within the sender's workspace or campaign, with a stated many-match policy (refuse, ask, or fan out); (b) keep organization-wide resolution and require an explicit target.
- Finding: d003 F29 (holds in part, gap, medium), held in `reports/d003/ledger-waiting.json` ("proposed amendment, design not settled").
- Report (d003, Proposed amendments): "F29. Resolve `os=` and `role:` recipient selectors within the sender's workspace or campaign, not the whole organization, and name the many-match policy in `specs/Cross-Agent-Messaging.md` and the capabilities fragment."
