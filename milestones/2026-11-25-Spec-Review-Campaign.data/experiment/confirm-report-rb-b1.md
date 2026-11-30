<!-- cspell:disable -->

# Batch rb-b1 report: reprobuild-specs (2026-11-28)

> Manager-only. It names private paths in `reprobuild-pm`.

STAGE A DONE · STAGE B DONE · STAGE C DONE (nothing new to file) · STAGE D DONE (nothing to confirm) · STAGE E DONE (no spec changed) · STAGE F DONE

## Preflight (A)

- **Owning repository.** All cited documents (`spec/*`, `Concept-Comparisons/*`, `Tool-Comparisons/*`) are in `reprobuild-pm`. That repository was called `reprobuild-specs` before it was renamed; the bundles were read at `c40c09c3b9`, an ancestor of `latest`. Its issues go in its own `issues/` folder (`AGENTS.md` "Filing a defect"; precedent `filing-report-reprobuild.md`). The repository is **PRIVATE** (`gh repo view`: `visibility PRIVATE`, `viewerPermission ADMIN`). The mainline is `latest`, which takes direct pushes.
- **Record shape.** The project's own `Provisional-Issue-Lifecycle.md` applies: Markdown records with a header table, statuses `provisional` → `confirmed` → `in-progress`. It wins over the `.org` shape, so `ah lint` does not apply (friction note).
- **Clone.** Fresh `--filter=blob:none` clones (not shallow; `is-shallow-repository` = `false`): reprobuild-pm at `e9c4cac6` (later `dc87f281`), and reprobuild at `dev` `fc789981f` and `agents` `ac855d89f`. Of the eight cited files, only `spec/Build-Engine-And-Scheduler.md` changed between the snapshot and the head (18 commits).
- **Push access.** A dry run succeeded, and the real pushes went through (below).
- **Duplicate search.** I grepped the 1047 live files in `issues/` for about 30 terms per finding. I also searched by file name the ledger of 1876 deleted issue files (`git log --diff-filter=D --name-only -- issues/`) and read the hits from history. A full-text pickaxe over history did not finish in a blob-less clone, so I did not do one (friction note).
- **Bound.** The tracker already holds 173 `provisional` records. I counted only the records this campaign files toward the bound of 10 (friction note). None were filed, so the bound was not reached.

## Checks (B)

There were ten checks. Each used a fresh sub-agent, never more than two at a time, in one of two dedicated working copies. Each checker got one finding (problem, trigger, fix, documents) and the `check.md` template, and no answers or other findings. I audited every transcript for reads outside its working copies, and all ten were clean. Every verdict is in `checks.json`.

| #   | Finding (cluster)                                                  | Checker verdict                 | Kind / sev (checker) | Decision                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| --- | ------------------------------------------------------------------ | ------------------------------- | -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0   | Post-run input identity can key a stale output (build-engine)      | **holds in part**               | design / medium      | **Not filed.** The checker did not see a defeater I found on re-reading: `spec/Edge-Derived-Identities.md` §3.3a "What no policy guarantees" says "Every policy observes an input's state when the record is made, after the edge exits … not as the edge saw it" and "The owner accepts this as part of choosing a policy … It is a property of the policy, not a defect this document closes." That is an owner-accepted trade-off, so it is an operator question (below). |
| 1   | BuildXL comparison: observed-input model unspecified (prior-art)   | already specified               | gap / low            | Not filed. The contract is in `Filesystem-Policy-And-Observed-Inputs.md` §"Observed Input Classification" and in `Incremental-Invalidation.md` Step 3 and §"Validation Criteria" ("creating an absent-probed file invalidates the action").                                                                                                                                                                                                                                  |
| 2   | Graph-production reads bypass the dependency model (build-engine)  | already specified               | design / low         | Not filed. The cited section carries the rider "Known gap: graph production is not yet an edge (campaign M18)" and the gate `tools/check_graph_production_known_gap.py`.                                                                                                                                                                                                                                                                                                     |
| 3   | BuildXL comparison: convergence has no release barrier (prior-art) | already specified               | gap / low            | Not filed. `Caching-Architecture.md` §"Cache Convergence" says "planned, not implemented" and already lists the downstream-consumption and winner-bytes questions. The work is planned as Distributed-Execution M5.                                                                                                                                                                                                                                                          |
| 4   | Known-incomplete Level 1 records remain reusable (build-engine)    | **holds in part**               | divergence / medium  | **Duplicate.** It is the in-progress `issues/2026-11-12-the-level-1-soundness-proof-…-own.md`. I added evidence: the code has still not landed at agents `ac855d89f`. The legacy-sidecar part goes against the memo's deliberate "served as before".                                                                                                                                                                                                                         |
| 5   | Bazel comparison omits tenant isolation (prior-art)                | already specified               | gap / low            | Not filed. `Distributed-Execution-Threat-Model.md` §3a (trust profiles, hardened profile, fail-closed per-platform table), §5, §8 and §9 cover it.                                                                                                                                                                                                                                                                                                                           |
| 6   | Level 1 scope proof vs contents of a lost batch (build-engine)     | already specified (holds, high) | contradiction / high | **Duplicate.** The checker upheld the defect, but it is already the provisional, awaiting-decision `issues/2026-11-17-a-kill-before-flush-loss-…-undeclared-write.md`. The finding repeats that record's option 1. I added evidence: the classifier still returns Level 1 on dev and agents. The alias/subtree part is not supported by the cited text.                                                                                                                      |
| 7   | Cache publication authority (prior-art)                            | already specified               | gap / low            | Not filed. Covered by `Peer-Cache.md` ("network adjacency is never authorization", issuer attestation), `Distributed-Execution-Threat-Model.md` T2/T3/G5 and `Binary-Caches.md` (trusted-public-keys).                                                                                                                                                                                                                                                                       |
| 8   | Cache tiers discard class/retention restrictions (build-engine)    | already specified               | divergence / low     | Not filed. `Edge-Determinism-And-Soft-Rebuild.md` §3.2 names all three behaviours as "Known gap(s), tracked under Warm-Runners WR8-D3", and the open item WR8-D3 carries the same 60-second trigger.                                                                                                                                                                                                                                                                         |
| 9   | direnv comparison: automatic entry not fail-closed (prior-art)     | already specified               | stale / low          | Not filed. `Shell-Direnv-Hook.md` §"Directory Trust Gate" is block-by-default, bound to the recipe closure, applied to every implicit activation, with `repro allow` and `repro deny`. The comparison file is stale (proposed correction below).                                                                                                                                                                                                                             |

## Counts

| Measure                                                  | Count                                                                           |
| -------------------------------------------------------- | ------------------------------------------------------------------------------- |
| Findings checked                                         | 10                                                                              |
| Held as written                                          | 0                                                                               |
| Held in part                                             | 2 (#0, #4)                                                                      |
| Upheld but already recorded                              | 1 (#6)                                                                          |
| Rejected (already specified, planned, or owner-accepted) | 8 (#0 after my defeater; #1, #2, #3, #5, #7, #8, #9). Reasons are in the table. |
| Duplicates (evidence added)                              | 2 (#4, #6)                                                                      |
| Filed as provisional                                     | 0                                                                               |
| Moved to open/confirmed                                  | 0                                                                               |
| Specs changed                                            | 0                                                                               |
| Plans filed                                              | 0                                                                               |
| Waiting in the ledger                                    | 0 (`ledger-waiting.json` is empty)                                              |

- **Precision.** Counting held plus held in part plus upheld-but-recorded, it is 3/10 = 0.30. Counting only what yielded new defects worth an issue, it is 0/10.
- **By cluster.** build-engine: 3/5 substantively real, but all 3 were already recorded or owner-accepted. prior-art-comparisons: 0/5.

## Commits (reprobuild-pm `latest`, pushed; remote tip `54022eea` equals local HEAD)

- `80201bed` adds a dated re-check to `issues/2026-11-12-the-level-1-soundness-proof-for-kill-before-flush-does-not-cover-the-affected-action-own.md` (finding #4).
- `54022eea` adds a dated re-check to `issues/2026-11-17-a-kill-before-flush-loss-can-hide-a-level-2-record-and-an-undeclared-write.md` (finding #6).

Both are docs-only and path-limited (`git commit --only`), with no trailers. No hook ran because the fresh clone has none. Nothing was written to any public repository.

The code evidence in both re-checks is my own `git grep` at reprobuild dev `fc789981f` and agents `ac855d89f`:

- `storedLevel1RecordReason` is absent on both.
- The `of mesKnownScopeLoss:` branch (agents line 10619) still says "The current action still publishes its own cache entry".
- `classifyEventLossDetail` returns `mesKnownScopeLoss` for `KillBeforeFlushPrefix` (dev 6365, agents 8668).

## Proposed corrections (below the bar; not made, since E is limited to open findings)

`Tool-Comparisons/tool-direnv-vs-reprobuild.md` is stale against `spec/Shell-Direnv-Hook.md`:

- The rows for `direnv allow` and `direnv deny`/`block`/`revoke` say "No direct equivalent yet / Missing". They should map to `repro allow [<path>]` and `repro deny [<path>]`, Direct, linking §"Directory Trust Gate".
- The `direnv hook SHELL` row says there is no "dedicated hook-install command yet". `repro shell hook <shell>` is specified.
- In "Main Takeaway", drop "explicit trust/allow semantics" and "explicit hook-install UX" from the gaps.

The comparison documents could also link each "Borrowed" row to its normative spec (findings #1, #3, #5, #7). That would stop future reviews from reading a mapping row as the contract.

## Settled only by an operator decision or a live run

1. **Finding #0 (operator decision).** `Edge-Derived-Identities.md` §3.3a accepts the after-the-run window, under which an input edited while its action runs keys a stale output. That sits in tension with `Incremental-Invalidation.md` §"Threat model and goals" "Stale results". The project already closes the window per provider: Nim (`Language-Conventions/Nim.md` "Which runs are stored", a before/after state check) and provider-compile ("provider-compile inputs changed while the compile ran"). Should the general recorder adopt the same before/after stability check, or does the accepted residual stand? If adopted, it becomes a spec amendment plus a provisional issue with an edit-during-run test.
2. **Finding #4 (decision).** The memo serves records whose sidecar is missing "as before". The finder proposes a producer-version discriminator, so that missing provenance does not mean complete. This is a design choice for the owner.
3. **Finding #6.** The existing record's options 1–3 still await the owner. A live run is needed to confirm it (the record's confirmation plan).
4. **Side observation (#9 checker, not verified by me).** On reprobuild `dev` the allow record still stores only the path (`writeFile(allowDir / hash, root)`), while `agents` has a `directory_trust` module. If so, the closed issue `2026-11-12-directory-trust-is-keyed-on-the-path-alone-and-gates-only-the-hook.md` (deleted in `a02697a4`) is fixed but awaiting promotion. A promotion check settles it.

## Friction notes

Seven entries are in `friction-notes-rb-b1.md`:

- what the bound counts;
- `confirmed` vs `open`;
- one checker per finding vs two sub-agents;
- missing `specs/Spec-Writing.md` / `Milestones-Files.md`;
- the pickaxe in blob-less clones;
- checker scope missing owner decisions;
- comparison documents drawing non-normative findings.

## Cleanup

I removed the four checker worktrees with `git worktree remove`. My clones `pm` and `rb` remain under the session scratchpad, and no operator checkout was touched.
