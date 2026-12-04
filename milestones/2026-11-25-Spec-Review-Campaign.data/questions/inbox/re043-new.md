<!-- cspell:ignore bringup -->

# New questions (confirm-re043 reconciliation)

These are findings that hold, that no question in `questions/index.tsv` covers, and whose report says the ideal design is still to be decided. All three come from batch d036 (codetracer-pm, `spec/Recording-Backends/Multi-Core-Recorder/`). No spec edit was made for any of them, and none has a record, because codetracer-pm's provisional bound was full.

## new:1: Founding-thread identity for macOS CPU-identity reads (d036 F07, ledger L1)

**Question.** `MCR-CPU-Identity-Reads-macOS.md` §4.2 step 4 keys founding CPU-identity reads by the thread's index in `task_threads`, and nothing ties that index to the replay thread. Which identity should the spec define for a founding read?

**Options.**

- (a) Define the key as creation order, and refuse the recording by name when more than one thread reads before the recorder's first initializer.
- (b) Record a creation-provenance identity for each founding thread, and match replay threads by it.

**Report quoted** (`reports/d036/ledger-waiting.json` L1; `checks.json` F07):

> "MCR-CPU-Identity-Reads-macOS.md §4.2 step 4 keeps founding CPU-identity reads keyed by the thread's index in task_threads; no stable relation between that index and the replay thread is specified (cpu_identity_bringup.nim:145 assumes creation order)."
> "why_waiting": "held by reading; provisional bound full (10 provisional + 1 variant in codetracer-pm); the ideal identity is not settled, so no spec edit"
> "proposed": "Define the key as creation order and refuse by name when more than one thread reads before the first initializer, or record a creation-provenance identity."

## new:2: Releasing a turn owner whose creator does not exist yet (d036 F08, ledger L2)

**Question.** `MCR-Deterministic-Scheduler.md` §4.1 refuses, by name, a turn owner whose recorded creator does not exist yet and does not follow the creator chain, so a valid three-generation recording (main creates A, A creates B, B owns the next turn) cannot be replayed. Should the scheduler release ancestors transitively now, or keep the refusal until the cooperative replay scheduler replaces the hand-off?

**Options.**

- (a) Release the nearest runnable ancestor until the chain's creations complete. Refuse cycles and inconsistent creation records. Test with three generations.
- (b) Keep the named refusal as the stated stopgap until the cooperative replay scheduler, and say so in §4.1.

**Report quoted** (`reports/d036/ledger-waiting.json` L2; `checks.json` F08):

> "why_waiting": "held; the owner called the hand-off a stopgap until the cooperative replay scheduler; whether to extend it transitively is a design choice"
> "proposed": "Release the nearest runnable ancestor until the chain's creations complete, refusing cycles and inconsistent creation records; test with three generations."
> report.md, Proposed amendments: "**F08:** release the nearest runnable ancestor transitively through the recorded creator chain. The owner called the present hand-off a stopgap until the cooperative scheduler."

## new:3: Writes that race `exit_group` (d036 F27)

**Question.** The core emulator replay contract ("O is an ordered operation", subsection "After the exit") discloses that a write racing `exit_group` can reach its real destination yet be missing from the recording, so replay stdout can be shorter than the native run's. Is such a write inside the capture contract, or does it stay a disclosed exception?

**Options.**

- (a) Bring it inside the contract: publish in-flight writes at the exit barrier.
- (b) Keep it outside the contract, but flag such a recording so that a replay does not claim full output fidelity.
- (c) Keep the disclosed exception as it is written now.

**Report quoted** (`reports/d036/report.md`, Proposed amendments; `checks.json` F27):

> "**F27:** decide whether a write that completes before `exit_group` is inside the capture contract. If it is, publish in-flight writes at the exit barrier; otherwise flag the recording."
> "The loss is real and the spec discloses it, so it is not a contradiction. ... The proposed choice (publish in-flight writes, or flag the recording) is reasonable, but the effect is limited to the last bytes of a write racing exit, so low."
