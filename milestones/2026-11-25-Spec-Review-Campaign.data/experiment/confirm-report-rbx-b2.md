<!-- cspell:disable -->

# Report, batch rbx-b2 (reprobuild+reprobuild-specs)

> Manager-only. It names private repositories and paths.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where things went

- **Tracker:** `metacraft-labs/reprobuild-pm` (private; renamed from `reprobuild-specs`), `issues/`, branch `latest`, pushed directly as fast-forwards.
  - Placement follows `reprobuild-pm/AGENTS.md` and `precedent/filing-report-reprobuild.md`. Public `reprobuild` has no `issues/`, and its records go to `reprobuild-pm`.
  - Nothing was written to the public `reprobuild`.
- **Clones:** full history (`--filter=blob:none`, `is-shallow-repository` = false).
  - reprobuild-pm was at `c55ad6d1` when cloned and `24cd512a` at filing. The cited specs are unchanged since the bundle commit `c40c09c3`.
  - reprobuild `dev` = `fc789981f2` (the bundle commit). `agents` = `54f59608fb`; the two cited reprobuild documents are identical on both branches.
- **Duplicates:** searched open `issues/`, `upstream-bugs/`, `milestones/`, and the 1839 deleted record paths in the history of `issues/`.
- **Checkers:** two independent sub-agents, one per cluster, five claims each. Each had its own worktrees, the finding text (problem, scenario, fix, citations) and the repositories, and nothing from the answers.
- **Tracker tip after the last push:** `6e281a9d`; `git ls-remote` equals the local HEAD.

## Counts

|                                                            | n                                                                               |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------- |
| Findings checked                                           | 10                                                                              |
| Held                                                       | 7 (S1, S3, S4, S5, P2, P3, P5)                                                  |
| Held in part                                               | 3 (S2, P1, P4)                                                                  |
| Rejected                                                   | 0                                                                               |
| Duplicates of existing records (evidence added, not filed) | 3 (S1, S2, P3)                                                                  |
| New records filed                                          | 5 (two of them each absorb two findings: S4+P1, S5+P4)                          |
| Filed as provisional                                       | 5                                                                               |
| Moved to `open` by comparison of documents                 | 2 (S4+P1 record, P2 record)                                                     |
| Specs changed                                              | 2 files in one commit (`e2cdd346`), for one finding                             |
| Plans filed                                                | 0 (the gap of each open record is its own record; no milestones file is needed) |
| Waiting in the ledger (`ledger-waiting.json`)              | 0 (the bound of 10 was not reached: 5 filed)                                    |

**Precision** (held, counted in full or in part, divided by checked) = 10/10 = 1.0. Held in full only: 7/10 = 0.7.

Severity changes by the checkers:

- S1 CRITICAL → high
- S2 CRITICAL → high
- S3 CRITICAL → **low** (the mode is off by default, and no shipped generator emits `build_uid`)
- S5 HIGH → medium
- P2 HIGH → medium
- P3 HIGH → medium
- P4 HIGH → medium
- P5 HIGH → medium

## Findings and records

| Finding                                                                                     | Verdict                                                                                                                                            | Disposition | Record (reprobuild-pm `issues/`)                                                                                                    | Commit                 |
| ------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- | ----------------------------------------------------------------------------------------------------------------------------------- | ---------------------- |
| S1 CRITICAL broker "closed set" vs `pokInlineExecCall`                                      | holds (CONTRADICTION, high)                                                                                                                        | duplicate   | evidence added to `2026-11-12-the-closed-typed-broker-runs-command-lines-supplied-by-the-parent.md`: who writes `requiresElevation` | `f74b2494`             |
| S2 CRITICAL no completeness boundary vs a hostile action                                    | holds in part: it is the open owner decision T9/G42; the only new material is the shim's mute variable and disable ABI                             | duplicate   | evidence added to `2026-11-12-remote-path-sets-come-from-a-monitor-inside-the-lease-that-the-lease-can-bypass-the-threat.md`        | `5f2b65d2`             |
| S3 CRITICAL older launcher ignores `build_uid`                                              | holds (DESIGN, low)                                                                                                                                | provisional | `2026-11-29-an-older-sandbox-launcher-ignores-build-uid-and-runs-the-build-as-root.md`                                              | `1cd9d975`             |
| S4 HIGH partition by privilege vs mixed `dependsOn`; P1 HIGH action edges before live state | S4 holds; P1 holds in part (the real failure is the engine's `unknown dependency` rejection: every action edge fails and live state still applies) | **open**    | `2026-11-29-infra-apply-runs-every-action-edge-before-the-live-state-resources-it-depends-on.md`                                    | `f00fc860`, `6e281a9d` |
| P2 HIGH plan omits the action edges apply runs                                              | holds (medium)                                                                                                                                     | **open**    | `2026-11-29-repro-infra-plan-omits-the-action-edges-that-apply-then-runs.md`                                                        | `462f5648`             |
| P3 HIGH no demonstrated elevation transition                                                | holds (medium)                                                                                                                                     | duplicate   | evidence added to `2026-11-18-elevated-action-edges-run-in-the-parent-not-the-broker.md`                                            | `3aff6bed`             |
| S5 HIGH registration cached by `.runner`; P4 HIGH arbitrary commands cacheable              | S5 holds; P4 holds in part (its `dgNoRuntimeDependencies` premise is stale, and the undeclared-read scenario is covered by monitoring)             | provisional | `2026-11-29-runner-registration-is-a-cacheable-action-keyed-only-by-its-local-marker.md`                                            | `095aeb36`             |
| P5 HIGH extraction marker is not a tree contract                                            | holds (GAP, medium)                                                                                                                                | provisional | `2026-11-29-expand-archive-reuses-a-destination-by-its-marker-and-keeps-files-the-new-archive-dropped.md`                           | `4f50a065`             |

Other commits:

- `87e3fd4d`: MD012 fix to the three records with added evidence.
- `e2cdd346`: the spec change.
- `6e281a9d`: the R1 record names the spec commit.

The S5+P4 record was narrowed before filing. On `agents`, `binary_cache_build_actions.nim` never substitutes an edge that pins no `expectedOutputDigest`, so the cross-host half is closed there. That fix has not yet reached `dev`. The record keeps only the local-cache half.

## Confirmation (stage D)

- **R1 (S4+P1) → open.** `git grep` and `git log -S --follow` show two things. The sentence the status document attributes to the spec ("Phase G can simplify by running ALL action edges before ALL live-state items in the first cut") is not in `spec/` or `milestones/`, and never was in that spec's history. The spec's own example makes an action edge `dependsOn` a live-state `fsSystemFile`. The commands and output are in the record.
- **R2 (P2) → open.** The specs say the plan carries the lowered build graph and names every privileged operation. The status document says the `repro infra plan` caller discards `buildActions`. The code at `agents` confirms it (`runInfraPlan` passes no `outBuildActions`; apply and sync do). The commands and output are in the record.
- **R3, R4, R5 stay provisional.** Each needs running software. Each record carries its test plan.
- No software was built or run on this host.

## Spec change (stage E)

`e2cdd346 spec(elevation): order an apply by dependency, not by privilege`, in `spec/Elevation-And-Privileged-Operations.md` and `spec/Windows-System-Resources.md`:

- One dependency graph across live-state resources and action edges, in both directions.
- The single broker is launched when the first privileged operation becomes ready and kept for the apply; still one prompt.
- A failed or skipped operation blocks its dependents transitively.
- A `dependsOn` that names nothing fails at compile time.
- The runner example gains the `address` that its second edge already depended on.
- The new parts are marked "Draft design, Proposed".
- The gap from today's code and status document to the spec is the R1 record.

No spec change for R2: both specs already describe the plan the record asks for, and the record is the gap.

## Proposed amendments I did not make (unsure, or not mine to make)

1. **reprobuild `docs/windows-system-resources-status.md`** (public product repository; it is an implementation-status document, not a spec):
   - row G cites a spec sentence that does not exist;
   - row G calls the runner chain "COMPATIBLE";
   - row G still describes `dgNoRuntimeDependencies`, which the code removed.

   Correct this when the R1 code lands, on `agents`, without citing private specs.

2. **R3:** model a registration with an external service as a live-state resource (observe, reconcile, deregister), and make `cacheable` default to false for `inlineExecCall`. This changes the spec's motivating example and the action-edge story of Phase G. It is a design decision for the owner.
3. **R4:** staged extraction with an atomic publish, and the whole tree as the output. This also changes the M3f amendment's in-place `-Force`. I am confident in the direction but not in the publish mechanism on Windows (junction or rename while the runner holds files open), so I left it as a proposal.
4. **R5:** mandatory features in the manifest plus a capability query by the invoker. The format choice belongs to the launcher's owner.

## What only a live run or an operator decision can settle

- **R1:** whether `runInfraApply` with the real dispatcher fails with `unknown dependency` (predicted from the code); the Windows `--no-elevate` blocking case.
- **R2:** what `repro infra plan --json` prints for an action-edge-only profile.
- **R3:** a stale `.runner` skipping re-registration (test against a fake service).
- **R4:** stale members surviving `Expand-Archive -Force` on Windows, and the same with `unzip -o`.
- **R5:** an old launcher built at a commit before `build_uid` support runs the payload as uid 0 (VM or container as root).
- **Owner decisions:** the existing decisions in the closed-typed-broker record and the remote-path-sets record now carry the review's additions. Whether the dependency-ordered apply in `e2cdd346` is accepted is the owner's: the agent wrote "Proposed", not "Approved".

## Process notes

See `friction-notes-rbx-b2.md`. In short:

- the generator left `fields` empty for the sandbox cluster;
- "two sub-agents" against "only the finding's text";
- the per-batch reading of the bound of 10;
- no `Spec-Writing.md` in reprobuild-pm;
- markdownlint and typos are not on PATH, which cost one follow-up lint commit;
- findings from different clusters that describe one defect.

## Late note

After the report was written, checker P's last background search reported back, and none of its five verdicts changed. That search found `actionsRunnerZip` only in the spec example and in two test files on `agents`; no product profile uses the name. Part of the search failed with `index-pack failed`, most likely because I had already deleted the scratch clones it was reading. Nothing filed rests on that search.
