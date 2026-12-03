<!-- cspell:ignore runquota -->

# New questions raised while applying the ed028 decisions

None of these blocked an edit: each decision was applied as written, and the
open part is carried in the spec as a status marker or a "Decision Needed"
that links to its issue record. All three are in reprobuild-pm.

## N1 (from Q-615): how far does a death by signal disable cache hits?

The spec's loss-class contract gives a new loss class Level 2 unless a row proves it can be narrowed. So "monitored process terminated by a signal" disables cache hits for the whole session. The drafted wording said "loses cache hits for that action". Because every kill-before-flush loss is also a death by signal, the same row folds macOS and Windows kill-before-flush to Level 2 as well. That is the interim grading Q-616 did not choose.

- **Keep Level 2 (session-wide)**, as landed in `1e23de1c`. This is sound with no proof needed. A build whose tool kills its own helpers gets no cache hits for the rest of the session.
- **Narrow to Level 1**: withhold the action's own record and invalidate its declared outputs. This needs a soundness proof that an undeclared write or a read that crossed processes cannot escape. The LF-7 record argues that no such proof exists, so this option means amending Failure-Semantics.md.
- **Level 2 only when the dead process had a mutating or IPC call in flight.** This needs per-call state, which brings back part of the hot-path cost the operator declined.

Evidence: `spec/Monitor-Loss-Path-Invalidation.md` §"Contract For Future Loss Classes" ("Without a row here, the classifier defaults to Level 2") and §"Per-Loss-Class Table". `answers-for-sessions.md` Q-615 drafted wording. Q-616 Answer ("No interim grading change was chosen").

## N2 (from Q-619): macOS teardown of a run that io-mon does not monitor

On macOS, teardown now kills the identities in io-mon's tree ledger. A run with no io-mon monitoring, such as the `runquota run` bridge, has no ledger, so there is nothing to kill by identity. The bridge's text, "a process that means to outlive the build leaves the group", may also be an intended exception to "no escape".

- **Require monitoring for teardown**: RunQuota starts every macOS run under io-mon's tree guard, at least in census-only mode.
- **RunQuota keeps its own identity ledger**, from a launcher census, for unmonitored runs.
- **Exempt the bridge**: requirement 2 names it as an exception, and its survivors are reported.

The record also leaves open the lease state for a survivor while the supervisor is still alive.

Evidence: the record's §"Needs owner decision", option 1 "To decide" and "Also to decide". `spec/RunQuota-Protocol-And-Client-Libraries.md`, the `runquota run` bridge. `spec/Daemon-Process-Priority.md` §"Guaranteed process-tree teardown".

## N3 (from Q-629): the export marker for build-body bindings

Opt-in export is decided, but the syntax that marks a binding for export is not. Until it is chosen, the implementation and its reject test cannot be written.

- **`let x* =`**: the familiar Nim export star. The macro strips it, because Nim rejects `*` below module scope.
- **`target "..."` label**: reuses the named-target surface (Build-Graph-Collections.md, Named Targets).
- **An `exports:` list** in the package body.

Evidence: `spec/Project-DSL-Composition.md` §"Binding visibility" (the "Decision Needed" block). The record's §"Needs owner decision", option 1 sub-decision.
