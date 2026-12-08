<!-- cspell:ignore Configurables -->

# New questions (confirm-re047)

Two findings hold and wait on a design choice that no entry in `questions/index.tsv` covers.

## new:1 — How do logical-context ids and OS thread ids share `ThreadSwitch`'s id space? (codetracer-trace-format-spec)

- Finding: d052 F1, cluster `cov-codetracer-trace-format-spec-root`, "logical context ownership is not fully encoded for coroutine interleaving" (holds in part, low).
- Document: `nested-trace-correlation.md` §1.5 items 1–2 (public), with codetracer-pm `Mixed-Trace-Lua.md` §2.1.

**Question.** Coroutine (logical-context) ids and OS thread ids use the same varint namespace in `ThreadSwitch` and in a crossing's `thread_id`, and no rule keeps them apart, rules out reuse, or marks a context that moves to another OS thread. Which rule should the format state?

**Options.**

1. **Reserved ranges.** Context ids are allocated above a reserved OS-thread range. No id is reused within a recording. A context that moves to another OS thread is marked, and only the re-emitted close record carries `contiguous_on_one_thread = false`. This is the d052 proposal.
2. **A separate namespace.** Context switches get their own record or tag, and `ThreadSwitch` carries only OS threads.
3. **Leave it to each VM's spec**, as `Mixed-Trace-Lua.md` does today, and state that the general text does not define it.

**Report, quoted** (`reports/d052/report.md`, Proposed amendments):

> **F1** (`nested-trace-correlation.md` §1.5): state that logical context ids and OS thread ids share `ThreadSwitch`'s id space under a rule (for example, context ids allocated above a reserved OS-thread range), that ids are not reused within a recording, how a context that migrates between OS threads is marked, and that only the re-emitted close record carries `contiguous_on_one_thread = false`. Not made: the namespace rule is a design choice for the MT7 owners.

From `reports/d052/ledger-waiting.json` F1: "no text says how logical context ids and OS thread ids share the one varint namespace of ThreadSwitch and crossing thread_id in a multithreaded host, whether ids are reused, how a context migrates between OS threads, or when an already published open crossing record gets contiguous_on_one_thread = false ... The mixed path is unbuilt."

## new:2 — Is guarded collection membership ever deferred past emission? (reprobuild-pm)

- Finding: d054 F20, cluster `rb-dsl-package-model-and-stdlib`, "deferred membership cannot be represented by the specified persisted schema" (holds, medium).
- Documents: `spec/Build-Graph-Collections.md` (Phase Positioning; Conditional enrollment under variants; Persistence, `TargetMemberRef`), and `spec/Configurable-System.md` (`defer:` block).

**Question.** `Build-Graph-Collections.md` says stage 3 finalizes regular Configurables and also says membership guarded by them is deferred until materialization, but the persisted `TargetMemberRef` row has no field that can carry a guard. Is membership always concrete when emitted, or does the persisted row gain a guard?

**Options.**

1. **Concrete at emission.** Regular Configurables are final before stage-4 emission, so membership is always concrete. Only an explicit `defer:` block defers, and the "deferred contribution" text is removed.
2. **The row gains a guard.** `TargetMemberRef` gets a field naming the deferred contribution or predicate, and materialization forces it.

**Report, quoted** (`reports/d054/report.md`, Proposed amendments, not made):

> **F20:** `Build-Graph-Collections.md` says both that stage 3 finalizes regular Configurables and that their guards are deferred to stage 5; `Configurable-System.md`'s `defer:` block adds a third reading. Two designs fit, so I did not choose:
>
> - membership is concrete at emission, and only `defer:` defers;
> - `TargetMemberRef` gains a guard.

From `reports/d054/ledger-waiting.json` F20, `expected`: "Not specified. Proposed: either regular Configurables are final before stage-4 emission (so membership is always concrete, and the deferred path is only the explicit defer: block), or TargetMemberRef gains a guard field naming the deferred contribution." Code: `runtime_core.nim` `collect*` registers only concrete members, and no deferred-guard path exists.
