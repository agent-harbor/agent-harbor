<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r2rb-b1 (reprobuild-specs = reprobuild-pm, 12 rb clusters)

> Manager-only document. It names private paths. Do not paste it into any public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (stage A)

- Every cited document is in the private `metacraft-labs/reprobuild-pm` (formerly reprobuild-specs; `gh` reports PRIVATE, viewer ADMIN). Its mainline `latest` takes direct pushes. The fresh clone had no managed hooks. Its records are Markdown with a header table, per `Provisional-Issue-Lifecycle.md` in that repository, and the tracker spells the demonstrated state `confirmed`. `ah lint` does not apply.
- Fresh `--filter=blob:none` clone with full history (11,056 commits): `latest` `c4688376` at the start, `b1225a1a` at the end. Code was read at reprobuild `agents` `54c7afeab` (public; nothing written there).
- Duplicate search: open `issues/` grepped for each cited document and for keywords; names of deleted records via `git log --diff-filter=D -- issues/` (3,488 entries), plus milestones grepped.

## Counts

|                                    | n                                                                                                                       |
| ---------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| Findings checked (`file_first`)    | 10                                                                                                                      |
| Held                               | 4: F2, F4, F5, F6 (F10 also held but is listed under duplicates; see the table)                                         |
| Held in part                       | 2: F3, F8 (both are open items the spec already records and tracks)                                                     |
| Rejected                           | 3: F1 (does not hold), F7 (already specified: reviewer miss), F9 (already specified: spec lags code)                    |
| Duplicates                         | 7: F2, F3, F5, F7, F8, F10 of existing records; F6 of F4                                                                |
| Filed as provisional               | 0                                                                                                                       |
| New records                        | 1 (F4+F6), filed `confirmed` because a search over the specs demonstrates the absence                                   |
| Moved to open (`confirmed`)        | 1 (that record)                                                                                                         |
| Evidence added to existing records | 2 (F3, F5). F2, F7, F8 and F10 already carried another batch's addendum for the same finding, and nothing new was found |
| Specs changed                      | 2 commits: `spec/CLI/allow.md` (spec lags code) and `Tool-Comparisons/tool-direnv-vs-reprobuild.md` (F9)                |
| Plans filed                        | 0                                                                                                                       |
| Waiting in the ledger              | 0                                                                                                                       |
| Deferred, untouched                | 235                                                                                                                     |

**Precision.** Strictly held / checked = 4/10 = **0.4**. Counting held-in-part and F10 = 7/10 = **0.7**. Novel findings (not already recorded in the tracker or spec) = **1/10** (F4/F6, one defect raised twice).

## Verdicts (full text and the checkers' JSON in `checks.json`)

1. **F1, does not hold.** Profile-Compilation-Model §"Sandboxing — out of scope for this milestone" is a recorded owner decision: the user compiles their own profile under their own account. Multi-tenant compilation is named only as a future requirement that would reopen the design. No spec states the multi-tenant use the finding relies on.
2. **F2, holds; duplicate.** §4 "no privileged writer" and §5.2 "the later rename wins, whatever output digests either record states" are quoted verbatim. The defect is already recorded in `2026-11-12-the-action-cache-root-is-shared-by-several-users-with-no-trust-model.md`, which batch rb-b6 extended today with the same quotes and argument. Nothing added.
3. **F3, holds in part; duplicate.** ESL §4.1 and §7 already list the boundary as open and cite `2026-11-16-the-system-daemon-has-no-specified-service-account-or-endpoint-access.md`. Medium, not Critical. The addendum records that kernel peer-identity primitives already exist (`repro_daemon_core/ipc.nim`).
4. **F4, holds** (GAP, High). Identity is taken after the run, and Incremental-Invalidation Step 5 records it with no check against what the action read. Only the Nim provider's manifest and test certificates guard this.
5. **F5, holds; duplicate** of `2026-11-12-repro-certify-exits-0-when-no-certificate-was-issued.md` (owner decision pending). The addendum adds the script case, `--no-certify` accepted on the issuance verb, and that no in-tree consumer depends on the exit code (Medium).
6. **F6, holds; the same defect as F4**, from Algorithms-And-Complexity and Domain-Types. Merged into F4's record.
7. **F7, already specified: reviewer miss.** The Recognition contract already requires that an unclaimed package fails. It cites the open record of the engine's divergence, `2026-10-04-standard-example-default-builds-exit-with-empty-action-graphs.md`, whose 2026-11-28 addendum covers this.
8. **F8, holds in part; duplicate.** Named-Lock-Files §0.1 says coverage is undecided and links `2026-11-12-workspace-lock-names-…`. That record has a 2026-11-29 addendum with the certificate point. Medium.
9. **F9, already specified: spec lags code.** Shell-Direnv-Hook.md specifies a block-by-default trust gate bound to a digest of the recipe closure, with `repro allow`/`repro deny`, and `directory_trust.nim` implements it. The comparison document was out of date and is corrected. The checker's side finding, `CLI/allow.md` "per path, not per content", contradicted Shell-Direnv-Hook.md and the code. It is corrected too.
10. **F10, holds (Medium); duplicate** of `2026-11-12-build-body-bindings-are-exported-by-default-…`, whose 2026-11-29 addendum (rb-b5) states exactly this cross-provider realization gap. Nothing added.

## Commits (all reprobuild-pm `latest`, pushed; `git ls-remote` = `b1225a1a`)

| Commit     | What                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `d40a22d0` | New record `issues/2026-11-29-an-input-edited-while-its-action-runs-is-recorded-with-its-new-identity-against-the-output-of-the-old-one.md` (F4+F6)                                                                                                                                                                                                                                                                                                          |
| `d26a6814` | F3 evidence in `issues/2026-11-16-the-system-daemon-has-no-specified-service-account-or-endpoint-access.md`                                                                                                                                                                                                                                                                                                                                                  |
| `54d45f10` | F5 evidence in `issues/2026-11-12-repro-certify-exits-0-when-no-certificate-was-issued.md`                                                                                                                                                                                                                                                                                                                                                                   |
| `70e63946` | F4 record: the cost of the fix, the proposed Step 5 wording, and the owner-decision mark                                                                                                                                                                                                                                                                                                                                                                     |
| `e656692e` | spec `spec/CLI/allow.md`: trust covers the recipe closure. **Gap record: none needed.** The code already matches: `libs/repro_dev_env_engine/src/repro_dev_env_engine/directory_trust.nim` `writeAllowRecord` writes `recipe=<digest>` and the check compares it with `recipeClosureDigest`, at reprobuild `agents` `54c7afeab` (landed as fix `8a5d10d4c`, resolved record `2026-11-12-directory-trust-is-keyed-on-the-path-alone-…`, closed in `a02697a4`) |
| `b1225a1a` | `Tool-Comparisons/tool-direnv-vs-reprobuild.md` (F9): the allow, deny, export and hook rows, and the takeaway. **Gap record: none needed.** It maps to already-specified commands: allow/deny are implemented (as above), and `repro dev-env export` and `repro shell hook` are specified in Shell-Direnv-Hook.md and CLI/shell.md. The implementation of `repro shell hook` was not verified                                                                |

Both spec commits are path-limited, carry no history and no mention of the review, and set no status.

## Confirmation (stage D)

The F4/F6 record moved to `confirmed`. The tracker's existing records count a document search that shows a rule is missing as demonstrating the gap. That search is `grep -rn -i -E '<mid-run change phrases>' spec/` at `c4688376`, with its output in the record. It finds the guard only in test certificates and the Nim provider. The behaviour itself (a stale hit after an edit during the run) is not tested. The record's Confirmation section has the integration-test plan: a barrier fixture, under `timestamp` and `checksum`, an A→B→A variant and a control.

## Proposed amendment not made (stage E)

**Incremental-Invalidation.md Step 5, item 5** (F4/F6): insert the record only when the identities describe what the action read.

- Paths the previous record lists are judged by a state taken before the run.
- Outputs of upstream actions in this build are judged by their recorded output state.
- Every other input needs a version (`st_ctim`, or the USN on Windows) older than the action's start by the racily-clean window.
- Otherwise the outputs serve this build and nothing is inserted.

I drafted this edit and reverted it before committing. Applied naively, it records nothing on cold builds for freshly generated inputs and in CI right after checkout. The owner traded soundness for speed on the default policy once already (2026-09-04), so the cost is the owner's call. The wording is in the record.

## Only a live run or an operator can settle

- F4/F6: the adversarial test (needs a reprobuild build and the barrier fixture), and the owner's acceptance of the fix's cost.
- Owner decisions already pending in the duplicate records: F2 (who may write a shared root), F3 (system daemon account and endpoint), F5 (certify exit status), F8 (which locks hooks and CI cover), F10 (shape of build exports).
- Whether `repro shell hook` is implemented (the comparison row maps to the spec).

## Notes

- Two general-purpose checkers, each with its own fresh clones under the scratchpad. Each was given only the claim text (fields, plus the finding's own paragraphs from the answer for the three candidates with empty fields), never the answers or my reasoning. Their clones were removed. My scratch clone of reprobuild-pm remains under the session scratchpad.
- Lint on every changed file: markdownlint-cli2 found nothing in these files (the repo has existing errors elsewhere), and typos 0. `lint-links`/lychee were not run.
- No `--no-verify`, no attribution trailers, nothing written to a public repository.
- Friction notes: 7 entries in `friction-notes-r2rb-b1.md`. The main one: 6 of 10 findings were re-finds of records other batches had already extended today or yesterday.
