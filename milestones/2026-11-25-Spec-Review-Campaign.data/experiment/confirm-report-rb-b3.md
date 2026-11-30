<!-- cspell:disable -->

# Filing report: rb-b3 (reprobuild-specs)

> **Manager-only document. It names private specifications and the private tracker. Do not paste it into any public tracker, commit message or document.**

Date: 2026-11-28. Ten `file_first` findings from two clusters (`rb-dsl-package-model-and-stdlib`, `rb-foundations-and-invariants`), bundle read at reprobuild-specs `c40c09c3`.

## Placement (stage A)

- `reprobuild-specs` was renamed `reprobuild-pm` (`~/m/repos/reprobuild-pm.toml`, `[extensions] previously`). `c40c09c3` is an ancestor of `reprobuild-pm` `latest`. Same placement as `precedent/filing-report-reprobuild.md`: `reprobuild-pm/issues/`, mainline `latest`, direct push (`AGENTS.md` "Landing a change").
- `reprobuild-pm` is **PRIVATE** (`gh repo view`: `visibility PRIVATE`, `viewerPermission ADMIN`). All records are there. Nothing was written to `reprobuild` (public), not even a branch.
- Fresh full-history clone (`--filter=blob:none`, `is-shallow-repository = false`). Record format: the tracker's own Markdown shape (`Provisional-Issue-Lifecycle.md` §3: header table with Status / Kind / Source / Recorded / Observed in / Area). Statuses are the tracker's: `provisional` → `confirmed`; "moved to open" below means `confirmed`. `.org` records and `ah lint` do not apply. Checks run: `markdownlint-cli2` (no errors in the touched files; 54 pre-existing errors elsewhere) and `typos` (clean), both from the repository's `nix develop`. No hooks are installed in the clone. No `--no-verify` was used.
- Duplicate search for each finding: grep over the open `issues/` by key terms, and the resolved-issue ledger (`git log --diff-filter=D --no-renames --name-only -- issues/`, 1895 paths) by key terms. Milestones were searched for plans.

## Counts

|                                                | n                                                                                           |
| ---------------------------------------------- | ------------------------------------------------------------------------------------------- |
| Checked                                        | 10                                                                                          |
| Held                                           | 5 (A1, A2, A5, B1, B2)                                                                      |
| Held in part                                   | 4 (A3, A4, B3, B5)                                                                          |
| Rejected                                       | 1 (B4: already specified)                                                                   |
| Duplicates (evidence added to existing record) | 2 (B1, B2)                                                                                  |
| Filed as provisional (new records)             | 5 (A1–A5)                                                                                   |
| Not filed although held (in part)              | 2 (B3: already planned; B5: below the bar)                                                  |
| Moved to open (`confirmed`) by a comparison    | 2 (A3, B1)                                                                                  |
| Specs changed                                  | 0                                                                                           |
| Plans filed                                    | 0                                                                                           |
| Waiting in the ledger                          | 0 (`ledger-waiting.json` is empty; the 5 new unconfirmed records are under the bound of 10) |

**Precision:** held / checked = 5/10 = **0.50**. Held or held in part = 9/10 = 0.90. Counting only what went into the tracker as a defect (5 new records plus 2 duplicates) gives 7/10 = 0.70.

The checks corrected or narrowed A3, A4, B3, B4 and B5. They upheld A1, A2, A5, B1 and B2 as written, with defeaters noted that the records carry. See `checks.json`. All checks ran at `reprobuild-pm` `826d4ca2`. Quotes were re-read by me at `b1965cdf` and the comparisons re-run at `7a762cd6`.

## Records (all in `reprobuild-pm/issues/`, pushed to `latest`, tip after push `72fd029a`, `git ls-remote` matches)

| ID  | Record                                                                                                                                                                      | Status                                                                                   | Commit(s)                      |
| --- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------- | ------------------------------ |
| A1  | `2026-11-28-a-configurable-of-an-activity-enabled-several-times-has-one-persistence-key-for-all-its-instances.md` (GAP, Medium)                                             | provisional                                                                              | `efc0d760`                     |
| A2  | `2026-11-28-a-finalizer-s-earlier-contributions-are-neither-owned-nor-retracted-when-withoverrides-refinalizes.md` (GAP, Medium)                                            | provisional                                                                              | `afce7262`                     |
| A3  | `2026-11-28-package-model-types-provider-assigned-resource-values-as-plain-expansion-time-strings.md` (CONTRADICTION, Medium)                                               | **confirmed** by comparison                                                              | `cd45efd7`, confirm `012be558` |
| A4  | `2026-11-28-a-package-validate-block-is-accepted-and-never-evaluated-so-a-violated-constraint-builds.md` (DESIGN, Medium)                                                   | provisional (the missing caller was measured by a search; the build outcome was not run) | `e8bfc0e0`                     |
| A5  | `2026-11-28-a-prforce-contribution-to-a-variant-is-a-solver-preference-that-a-lock-pin-can-overrule-silently.md` (CONTRADICTION, Low)                                       | provisional                                                                              | `5d650305`                     |
| B1  | existing `2026-11-12-hybrid-is-promised-to-detect-content-changes-it-cannot-see.md`: dated re-check with a new quote from `Algorithms-And-Complexity.md`                    | **confirmed** by comparison; still awaiting owner decision                               | `a11e2a69`, confirm `72fd029a` |
| B2  | existing `2026-11-12-c-c-treats-md-depfiles-as-complete-but-they-omit-include-path-misses.md`: dated entry (completeness is a declared flag for every report and converter) | unchanged, provisional (awaiting owner decision)                                         | `7a762cd6`                     |

## Not filed

- **B4 (rejected, already specified).** `Edge-Derived-Identities.md` §3.3a "What no policy guarantees" says every policy observes inputs when the record is made, after the edge exits. It lists the mid-edge rewrite, the probe created before the record and the membership change, and says "The owner accepts this as part of choosing a policy … It is a property of the policy, not a defect this document closes." The only possible addition is a cross-reference from Caching-Architecture's promise list (proposed correction below).
- **B3 (holds in part, already planned).** The symlink-target part is specified (`Monitor-Hook-Shim.md` "Resolution evidence"). The executable bit is known: `Edge-Derived-Identities.md` §2.1 says "The file-mode gap below is still open". It is also planned: `milestones/ReproOS-Campaign-Completion.milestones.org`, deliverable "Close the gaps the verification of Edge-Derived-Identities.md found", says "Executable bit: NOT STARTED anywhere". Under the guide, its evidence belongs to that plan. I did not edit the plan; see the proposal below.
- **B5 (holds in part, below the bar).** The `cas/` hardlink arm is off by default and forbids in-place writes. Archive relocation runs on a private staging copy with a keyed identity. What remains is a missing sentence (proposal below).

## Stage E: no spec changed. Proposed amendments for an owner or a later session

1. **B1 hybrid (owner decision).** Choose option 1, 2 or 3 of the record's "Needs owner decision". An agent cannot pick one. Under option 1, `Algorithms-And-Complexity.md` needs no change; under 2 or 3, its `Bytes_hashed` line changes.
2. **A3 Package-Model.** Replace `connectionString*: string` / `bucket*: string` in §"Capability types and platform modules" with a computed attribute of the resource. It would be typed, name its producer, be unknown until ready, and carry sensitivity. §"Activity declaration shape" would then say that a `renderConfig` body or `args` referencing it is ordered behind readiness and invalidated when the value changes. Not made: no such type exists in any spec. Inventing its name and semantics, and the path into rendered files that no spec specifies, is design work, and I was not confident of it.
3. **A5 prForce.** Proposed text for §"Solver-Phase Resolution": "A `prForce` contribution is a hard constraint of the solve; a lock pin or gated `uses:` constraint that excludes it makes the solve unsatisfiable, and the diagnostic names both origins." Add a matching Draft-design bullet in the status block. Not made: whether a lock pin should yield to a force (making the lock stale) or conflict with it is an owner choice, and how lock regeneration treats pins was not read.
4. **B3.** Add to the ReproOS-Campaign-Completion deliverable above that `Domain-Types.md` § "Observation Records" (`MonitorObservation`) needs a metadata-result field, or a rule that a permission or mode query is fingerprinted. Neither the plan nor Domain-Types names it.
5. **B4.** Cross-reference §3.3a "What no policy guarantees" from `Caching-Architecture.md` §"What the cache does and does not promise".
6. **B5.** State in `Algorithms-And-Complexity.md` §"Install Realization", or in the write protocol's step 3, that an in-place runtime-binding rewrite never writes through an inode shared by a prefix-materialization hardlink from an adapter directory (such as an install mirror). It breaks the link first.

## What only a live run or an operator decision can settle

- A1, A2, A5: the tests in each record's Confirmation (reprobuild `agents`, unit and solver level; no heavy build was started here). The A2 prediction comes from reading `shallowClone` / `finalizeIncremental`.
- A4: a DSL end-to-end build with a violated `validate:`. The search shows no build-path caller, and that a non-lambda body is dropped at macro time.
- B1, B2: owner decisions (both records list the options). B2's compiler behaviour is measured in the record; its reprobuild test waits on the decision.
- A3: the behaviour test waits for computed attributes in the DSL.
- Operator: whether a quoted comparison counts as confirmation under the tracker's lifecycle, or must become a gate under `tools/` (friction note). Also how the 10-issue bound counts against the tracker's existing ~173 provisional records (friction note).

## Notes

- The checkers were two sub-agents, each in its own clone under the scratchpad, each given only the finding text and the repositories. Neither saw `answers/`, the candidates file or the other checker's work. Their JSON is folded into `checks.json`.
- Scratch clones are in the session scratchpad. Nothing was written to `~/m`. No `ah ask`, no online reviews.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no change; proposals above) · STAGE F DONE
