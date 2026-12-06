<!-- cspell:disable -->

# Report: r4mdg (metacraft-dev-guidelines, round 4)

Date: 2026-11-29. The specs were read at metacraft-dev-guidelines `latest` `82dce5b`, which is both the bundle commit and the tip at the start of the batch. Issues are filed in `metacraft-labs/metacraft-pm` `issues/`, branch `latest`. That placement follows the precedent and round 2: dg has no `issues/` folder, and its recording policy points to pm. Both repositories are private (`gh repo view`: PRIVATE, ADMIN), so the public/private split does not apply. The clones under `work/` have full history (`--filter=blob:none`). The checkers each worked in their own copy, `work/checkA` and `work/checkB`.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Counts

|                                                                                                    | n                                                          |
| -------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| `file_first` findings                                                                              | 10                                                         |
| Duplicates of existing records (still standing at `82dce5b`, evidence added, not sent to checkers) | 4 (findings 1, 2, 6, 9)                                    |
| Checked by an independent checker (2 sub-agents)                                                   | 6                                                          |
| Held                                                                                               | 1 (finding 3)                                              |
| Held in part                                                                                       | 5 (findings 4, 5, 7, 8, 10)                                |
| Rejected                                                                                           | 0                                                          |
| Already specified: reviewer miss                                                                   | 1, part of finding 7 (its gate is planned as STP4)         |
| Already specified: spec lags code                                                                  | 0                                                          |
| Filed as `provisional`                                                                             | 0                                                          |
| Filed and moved to `open` (demonstrated by a comparison over the texts before filing)              | 3 (findings 3, 4, 8)                                       |
| Specs changed                                                                                      | 2 commits                                                  |
| Plans filed                                                                                        | 0 milestone files. The 2 open records serve as gap records |
| Waiting in the ledger                                                                              | 1 (finding 5)                                              |

**Precision** (held ÷ checked):

- Full holds only: 1/6 = 0.17.
- Counting holds in part: 6/6 = 1.0.
- Counting the 4 still-standing duplicates as held, over all 10 findings: 5/10 counting full holds only, 10/10 counting holds in part.

The checkers lowered the reviewer's severity on every finding, either to medium (3, 4, 5, 8) or to low (7, 10).

The provisional bound was already full before this batch: pm held 10 `provisional` records observed in dg. The three records I filed were each demonstrated by a comparison and filed `open`. The one finding that needs a test went to `ledger-waiting.json`.

## Verdicts (also in `checks.json`)

| #   | Finding                                                                            | Verdict                                                                                                                                                                                                                                                                                                                                                   | Record (metacraft-pm `issues/`)                                                                                                                 | Commits                       |
| --- | ---------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------- |
| 1   | Durable S3 copy may fail silently                                                  | duplicate                                                                                                                                                                                                                                                                                                                                                 | `2026-11-29-the-prescribed-s3-mirror-fails-on-every-windows-leg-...md` (open, decision needed)                                                  | evidence `7788156`            |
| 2   | `CI_RUNNER_MODE` vs self-hosted only                                               | duplicate. Both statements stand (lines 1302, 1337, 1420). The newer inline form does not reconcile them                                                                                                                                                                                                                                                  | `2026-09-24-ci-runner-mode-policy-conflicts-with-hosted-runner-ban.md` (open)                                                                   | evidence `7788156`            |
| 3   | §3 example has no platform dimension                                               | **holds** (contradiction, medium). The reusable workflow it calls does not exist yet, and the setup-dev-env README repeats the pattern                                                                                                                                                                                                                    | `2026-11-29-the-shared-dev-env-example-matrix-has-no-platform-dimension-and-sends-every-leg-to-a-github-hosted-runner.md` (open)                | `d96d03c`, gap `f7a8cbc`      |
| 4   | Docker and nested VMs universal vs ephemeral runners lacking them                  | **holds in part** (contradiction, medium). Holds: the two sets of statements conflict, and the "no KVM" fact appears 4 times. Does not hold: the author is not left without guidance (step 3 gives a working label set), and the KVM side is probably stale (pm 2026-10-11 record: infra#1847 deployed)                                                   | `2026-11-29-ci-workflow-standards-calls-docker-and-nested-kvm-universal-and-then-says-ephemeral-runners-lack-them.md` (open, awaiting decision) | `86fc9ed`                     |
| 5   | Org-wide App token reachable from build and test code                              | **holds in part** (design, medium). Holds: the job credential helper is installed for every later step, and no policy text sets a trust rule by event. Does not hold: fork PRs get no secret; the host boundary is a general rule; not narrowing is a recorded decision; `.git/config` persistence is fixed                                               | none: bound reached, in `ledger-waiting.json` with its test plan                                                                                | none                          |
| 6   | Record-store example uses the base SHA                                             | duplicate (line 1856 unchanged)                                                                                                                                                                                                                                                                                                                           | `2026-11-28-the-record-store-example-resolves-siblings-...md` (open)                                                                            | evidence `7788156`            |
| 7   | §3.3 says CI runs the fleet's Reprobuild, but the deployed fleet runs an older one | **holds in part** (stale, low). Holds: the sentence is false today for the NixOS servers, and the text says so itself. Does not hold: the gate already exists in the plan (pm `milestones/Single-Tool-Pins.milestones.org` STP4 `stp4_fleet_reports_the_pinned_version`, STP2 note), and workstations already run the pin. A planned item is not an issue | none                                                                                                                                            | none                          |
| 8   | Five-leg matrix vs runner availability                                             | **holds in part** (contradiction, medium). Holds: the MUST five-class ephemeral matrix sits beside an `eph-win-x64` pool that is runtime-disabled and persistent Windows runners in metacraft-labs only, and the exception clause sits under the Nix section. Does not hold: a queued leg does not count as coverage                                      | `2026-11-29-the-mandatory-five-leg-reprobuild-matrix-has-no-served-windows-x64-leg-outside-metacraft-labs.md` (open)                            | `f88d183`, progress `f7a8cbc` |
| 9   | Branch-filter guard cannot run when its workflow is filtered off the mainline      | duplicate                                                                                                                                                                                                                                                                                                                                                 | `2026-11-28-the-trigger-guard-cannot-run-...md` (provisional)                                                                                   | evidence `7788156`            |
| 10  | Scalar `test-cmd` vs the `dev-exec` argument-vector contract                       | **holds in part** (gap, low, below the bar). Holds: how `test-cmd` is split into arguments is unspecified. Does not hold: the `dev-exec` argument contract is implemented and tested, §1 gives the `bash -c` route, and nothing parses `test-cmd` today                                                                                                   | none: proposed correction below                                                                                                                 | none                          |

metacraft-pm `latest`: `33c4301..f7a8cbc`, 5 commits pushed by fast-forward: `7788156`, `d96d03c`, `86fc9ed`, `f88d183` (`33c4301..f88d183`), then `f7a8cbc`. No hook in the clone, no `--no-verify`, no trailers. The new records add no findings under `markdownlint-cli2` from pm's dev shell. The run reports 5 errors, all in older records. I re-ran the evidence command in each record and pasted its exact output.

## Spec changes (metacraft-dev-guidelines `latest`, `82dce5b..24a2782`, direct fast-forward)

| Commit                            | Change                                                                                                                                                                                                                                                                                                                         | Gap record                                                                                                                                                                                                                          |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `89a7e9d` docs(ci-shared-dev-env) | The §3 example now has one matrix entry per flavor and leg (5 reprobuild, 3 nix), self-hosted label arrays, and `runs-on: ${{ toJSON(matrix.runner) }}`. Declaration 1 names flavors and legs. §3.1 replaces "Self-hosted runners follow the same shape" with a pointer to the leg-omission exception in CI Workflow Standards | pm `issues/2026-11-29-the-shared-dev-env-example-matrix-...md` § "Gap from the policy to the implementation": the setup-dev-env README Quick start, and the unwritten `test-with-dev-env.yml`, which must accept a JSON label array |
| `24a2782` docs(repo-requirements) | Drops the alias list (`eph-linux-x64`, …) from the five-leg bullet. CI Workflow Standards owns the classes and marks `eph-linux-x64` retired (RC5, line 751). This removes the duplication found under finding 8                                                                                                               | No implementation gap: the text now matches the owning document's line 751. The record's § Progress lists what remains of finding 8                                                                                                 |

Gates:

- `just check-links` under `nix shell nixpkgs#lychee`: 0 in-repo broken links, exit 0. The 23 out-of-repo links are reported as NOT CHECKED, by design.
- markdownlint: 225 MD060 findings. That is the count round 2 measured on the untouched tree, and none are in the lines I changed. dg has no flake, so its gate tools are not pinned (friction note).
- Neither edit adds a status line, history, or any mention of the review.

## Proposed amendments (not made)

1. **Finding 4:** state runner capabilities once, in § Label vocabulary, and move the temporary Docker and KVM exceptions into the runner issues. Then correct the KVM sentences after a `/dev/kvm` probe on a `garm-*` runner. Not made for two reasons: whether a policy keeps temporary exceptions is the owner's decision (the record carries "Decision needed"), and the deployed KVM state needs a live probe.
2. **Finding 8:** have § `repro build` / `repro test` run on all five platforms point to the exception clause; file an infra record for the disabled `<org>-win-hms` pool; fix pm `infrastructure/ci-platform-matrix.md` line 33, which still names `eph-linux-x64` as an alias. Also align `windows-runner-001` (§ Canonical runner labels) with `win-ci-vm-001` / `win-ci-bare-001` (§ Verifying). Not made: the exception wording is a policy choice, and I did not verify the runner names.
3. **Finding 10:** say in §3 that `test-cmd` names one program and its arguments, split on whitespace with no shell, and that a command needing a shell uses `bash -c` as §1 says. Alternatively, make it a `just` target name. Below the bar, so this goes on the document's list of corrections.
4. **Finding 7:** §3.3's dated fleet status ("checked 2026-11-28 …") is a current-state note that STP2 and STP4 already carry. Under the ideal-design rule it would go, but the repository's `documentation-conventions.md` allows status notes. Round 2 left the same question to the operator.

## Only a live run or an operator decision can settle

- **Live runs:**
  - `test -c /dev/kvm` and `docker info` on `[self-hosted, linux, x64]` and `[…, gpu]` ephemeral runners (finding 4).
  - A `[self-hosted, windows, x64]` job in agent-harbor or blocksense-network (finding 8).
  - The attack-shaped test of the job credential helper (finding 5, ledger).
- **Operator decisions:**
  - Where temporary runner exceptions live (finding 4).
  - Whether the "do not narrow within category 2" token decision stands (finding 5).
  - Mirror-failure signal and retention (finding 1's existing record).
  - Runner-mode precedence (finding 2's existing record).
  - Whether policy repositories keep current-state notes (finding 7).
  - Whether the 10 older provisional dg records are confirmed or closed before more are filed.

## pending push to agents

None. No commit touched agent-harbor or platform.

## Files

- `checks.json`: 10 verdicts.
- `ledger-waiting.json`: finding 5, with its confirmation plan.
- `friction-notes-r4mdg.md`: 4 entries.
- This report.

Nothing was stashed, reset or deleted.
