<!-- cspell:disable -->

# Report: ct-b2 (codetracer-specs → codetracer-pm, cluster `trace-filters-and-recorder-conventions`)

> Manager-only. It names private paths in `codetracer-pm`.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec changes) · STAGE F DONE

## Counts

|                                                 | n                          |
| ----------------------------------------------- | -------------------------- |
| Findings checked (`file_first`)                 | 10                         |
| Holds                                           | 3 (F3, F4, F7)             |
| Holds in part                                   | 5 (F1, F2, F5, F8, F9)     |
| Does not hold                                   | 1 (F0)                     |
| Already fixed or specified                      | 1 (F6)                     |
| Duplicates                                      | 0                          |
| Filed                                           | 7                          |
| Filed as `provisional`                          | 1 (F9)                     |
| Moved to / filed `open`                         | 6 (F1, F2, F3, F4, F7, F8) |
| Not filed, below the bar (proposed corrections) | 2 (F5, F6)                 |
| Specs changed                                   | 0                          |
| Plans filed                                     | 0                          |
| Waiting in the ledger (`ledger-waiting.json`)   | 0                          |

Precision: 3/10 = 0.30 hold as written. 8/10 = 0.80 counting "holds in part". 7/10 = 0.70 filed.
Every one of the eight that held at least in part was corrected by its check: a narrower scope,
a moved quote, or a severity lowered from HIGH to medium for six of them. Only F4 stayed high.

Unconfirmed bound: the codetracer project had 4 provisional records from this campaign before me.
I added 1, so the count is now 5 of 10. Other batches of the campaign may have added more since.

## Where records went, and why

- `Trace-Filters.md` cited bare is the root file of **`codetracer-trace-format-spec`**. It is
  public and keeps its own `issues/`. `codetracer-pm/README.md` deviation register: "Keeps its
  specification in-repo and public". An earlier batch of this campaign already filed spec defects
  there. F1–F3 went there, citing only public sources: the spec, `codetracer-trace-format`, and
  `codetracer-python-recorder`, all public.
- `spec/...` documents are in **`codetracer-pm`** (private; formerly `codetracer-specs`). F4, F7,
  F8 and F9 went there, per recording-issues.md "Which repo" (CodeTracer and its recorders →
  `codetracer-pm/issues/`).
- Format: each tracker's own Markdown (header table, Observed / Expected / Evidence / Related /
  Confirmation), the same shape as the 2026-11-28 records of this campaign. `ah lint` does not
  apply because nothing is `.org`. `typos` ran clean.
- Landing: direct fast-forward push to `latest` in both. No hooks are installed in a fresh clone,
  nothing was bypassed, and each push took one attempt. Remote tips after the push equal local HEAD.

## Records

| F   | Verdict       | Tracker                      | File (`issues/`)                                                                                              | Commit   | Status                                                |
| --- | ------------- | ---------------------------- | ------------------------------------------------------------------------------------------------------------- | -------- | ----------------------------------------------------- |
| F1  | holds in part | codetracer-trace-format-spec | `2026-11-29-a-later-filters-exec-only-rule-drops-an-earlier-filters-redaction-patterns.md`                    | 90a967a  | open (measured)                                       |
| F2  | holds in part | codetracer-trace-format-spec | `2026-11-29-trace-filter-classify-takes-only-a-path-while-rules-select-packages-and-code-objects.md`          | d83897e  | open (section comparison)                             |
| F3  | holds         | codetracer-trace-format-spec | `2026-11-29-skipping-a-scope-does-not-say-where-calls-and-returns-across-the-skipped-frame-attach.md`         | fc7fc3a  | open (search shows the gap; consequence not measured) |
| F4  | holds         | codetracer-pm                | `2026-11-29-js-recorder-records-two-returns-when-finally-returns-and-none-for-a-frame-an-exception-leaves.md` | 1159f5ff | open (measured)                                       |
| F7  | holds         | codetracer-pm                | `2026-11-29-shell-wire-events-name-no-producer-so-a-background-jobs-events-land-in-anothers-frame.md`         | cfbbfa8c | open (measured)                                       |
| F8  | holds in part | codetracer-pm                | `2026-11-29-shell-recording-ends-at-descriptor-eof-and-background-jobs-write-after-exit.md`                   | d341fc0f | open (measured)                                       |
| F9  | holds in part | codetracer-pm                | `2026-11-29-wasm-boundary-recording-captures-no-host-write-to-a-modules-exported-memory.md`                   | 2dbf826b | provisional                                           |

Base tips before the pushes: trace-format-spec `fb8285b` (now `fc7fc3a`), codetracer-pm `fcc7fb23` (now `2dbf826b`).

## Measurements (in the records' Evidence sections)

- **F1**: a scratch integration test against `codetracer_trace_filter` @ 8794892. The crate's
  source is unchanged at `origin/agents` and `origin/dev`. Builtin alone: `password -> Redact`.
  Builtin plus a project rule that sets only `exec`: `password -> Allow`. Cause:
  `engine.rs` `patterns = rule.value_patterns.clone();` takes the last matching rule's patterns,
  even when that rule has none. The canonical spec neither requires nor forbids this.
- **F4**: the shipped instrumenter `dist` run under a counting `__ct` stub.
  `["enter0","enter1","ret1=1","ret1=2","enter3","enter2","ret3=3","ret0=undefined"]`: `f`
  returns twice, and `g`'s frame is never closed.
- **F7**: `bash-recorder/recorder.sh` from `git archive origin/agents` (b6d71ca9) on `f & g & wait`.
  `VAR name=a` (f's local) follows a STEP on g's line, and the events carry no producer id.
- **F8**: same recorder, FD 3 to a FIFO. The root exits at 90 ms, EOF arrives at 3050 ms (held by
  `sleep 3 &`), and three events follow `EXIT`.

## Rejected and not filed, with reasons

- **F0 (does not hold)**, "scope filtering is not separated from replay-essential capture".
  Trace-Filters.md §2 says "the trace records the _result_ of filtering (events that survived)",
  and §6 places the skip on "the per-event emission path". WASM-Instrumentation-Layer.md §1 says
  the boundary output is "a _log of host interactions_, not a trace", and that the trace is
  produced by re-executing. Divergence is a hard error (§6). No WASM component implements trace
  filters.
- **F5 (holds in part, below the bar)**, the MVP async stream. The spec already says "The call
  tree may not accurately represent logical async task boundaries until Phase 2" (Async Coherence
  section). Phase 2 and Milestone D plan the fix, and the runtime already emits ThreadSwitch per
  async context. Proposed correction: "Async and Concurrency Model" / "MVP" calls the stream "a
  flat event stream that is correct". That contradicts the stated limitation and the shipped
  runtime, so the paragraph should describe the per-async-context threads.
- **F6 (already fixed in code)**, `arguments` in arrows. `visitor.ts` `mkArrowEnterCall` passes
  the bound parameter names, and tests pin it. Proposed correction to `JavaScript-Recorder.md`:
  in "Function enter" (`__ct.enter(fnId, arguments)`), the "Semantics Pitfalls" arrow row
  ("Instrument identically to regular functions"), the "Event Mapping" row, and the Runtime API
  type `argsLike: IArguments`, say that arrows pass their bound parameter names (destructured
  leaves and rest included) and never read `arguments`.

## Stage E: why no spec was changed (proposed amendments)

Each open finding's fix is a design choice that the owner should make, and I was not confident
enough to make it in their place:

1. **F1**: the composition rule for value policies (append versus replace, and whether a later
   filter may relax an earlier redaction without saying so). This is security-relevant.
   Proposed: an algorithm in §4/§5 under which an omitted `value_patterns` keeps the earlier
   matching rules' patterns and relaxing a redaction is explicit, with expected-result fixtures.
   It also needs a decision on the crate's undocumented `inherit` value.
2. **F2**: replace §10's `classify(path: string)` with a scope descriptor (file, package,
   qualified code object), as the crate's `ScopeQuery` already does. Say in §6 that decisions are
   cached per code object where `obj` rules exist. This also requires changing the §10 claim that
   the Nim signature is canonical and the TF-M3 plan's "matches § 10 verbatim". The private design
   copy (`codetracer-pm/spec/Recording-Backends/Trace-Filters.md`) must change with it.
3. **F3**: pick a projection (nearest traced ancestor, or an opaque frame) and the pairing rule
   for unwinds through skipped frames.
4. **F4**: whether unwinding becomes part of the MVP. The spec calls it "Optional due to altered
   stack traces and performance cost", which is an owner trade-off. The completion-after-`finally`
   rule is less contentious, but choosing its means (wrapper versus rewrite) is design work.
5. **F7 / F8**: shell wire protocol producer ids, and the session-end and drain policy.
   `Shell-Recorder.md` "Trace Writing Pipeline" also still describes a pipe that the launchers no
   longer use (they stage FD 3 into a temp file). That is a stale-text correction for whoever
   edits the section.

No plan was filed: with no spec change there is no described design to plan towards yet. Each
record's Expected section carries the proposal.

## What only a live run or an operator decision can settle

- F9 (provisional): record a module that exports its memory, with the host writing argument
  bytes into it, then replay with `codetracer-wasm-recorder`. The plan is in the record. It was
  not run: it needs the instrumenter's runtime under Node plus a Go build of the recorder.
- F3: that two Tier-1 recorders actually build different trees (needs a second recorder with
  filtering).
- Operator: whether the F1 record, which shows a builtin redaction being undone, may stay in the
  public tracker (see friction notes). Whether the private `Trace-Filters.md` design copy should be
  removed or get its own records. The proposed amendments and corrections above.

## Disclosure

- I ran `git fetch` (remote refs only) in `~/m/codetracer-shell-recorders`, `~/m/codetracer-wasm-recorder`,
  `~/m/codetracer-wasm-instrumenter` and `~/m/codetracer-trace-format`, and no working tree was
  changed. Measurements ran from `git archive` copies in the scratchpad. The node, cargo, rustc and
  typos binaries came from `nix shell` / `nix run`.
- Content search of _deleted_ `codetracer-pm` records did not run: `git log -G` over a blob:none
  clone did not finish. The deleted records were searched by filename only (1442 names), and the
  live ones by content. See friction notes.
- Working copies remain under `work/`, `checker1/` and `checker2/` in this directory. The
  checkers' JSON answers are in `checks.json` (summarized, with my own verdict per finding).
