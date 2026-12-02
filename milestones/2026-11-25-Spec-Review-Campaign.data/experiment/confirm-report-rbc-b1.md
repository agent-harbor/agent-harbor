<!-- cspell:disable -->

# Filing report: rbc-b1 (reprobuild, clusters reprobuild-implementation-notes and reprobuild-user-guide-and-agent-docs)

> **Manager-only.** This report names private paths in reprobuild-pm. Do not paste it into a public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec edits; amendments proposed) · STAGE F DONE

## Preflight (A)

- All ten `file_first` documents are in **`metacraft-labs/reprobuild`**. The repository is public (`gh repo view`: `PUBLIC`), its mainline is `dev` at `fc789981f`, the same commit as the bundles, and agents land on `agents` at `97888974d`. It has no `issues/` folder of its own.
- Tracker: **`metacraft-labs/reprobuild-pm`**, which is private (`PRIVATE`, ADMIN, mainline `latest`, direct push). The placement follows `reprobuild-pm/AGENTS.md` ("Our own software, including every repository in the table above, goes in `issues/` here") and `precedent/filing-report-reprobuild.md`. Records use its Markdown shape (`metacraft-dev-guidelines/policies/recording-issues.md` and `Provisional-Issue-Lifecycle.md` §3), not `.org`, so `ah lint` does not apply. I ran `markdownlint-cli2` and `lychee --offline --include-fragments` on the three touched files. They gave 0 markdownlint errors in those files (the 60 reported are in other files) and 86/86 links OK.
- Clones: `--filter=blob:none`, full history (`is-shallow-repository` = false), in the session scratchpad. Nothing was written to `reprobuild`.
- **Bound:** `reprobuild-pm/issues/` at `de30b2f1` already holds **190** records whose Status is `provisional`. The brief caps unconfirmed issues for the project at 10 in total, and `campaign.md` §1.7 counts existing records against the cap. So the cap was reached before the batch started, and **no provisional record was filed**. Findings that hold but need running software wait in `ledger-waiting.json`. See friction note 1. The manager may have meant 10 per batch. If so, the three waiting findings can be filed from the ledger as they stand.
- Duplicate search: I grepped the 1085 open records for every cited document and key term. I listed the deletion ledger (`git log --diff-filter=D --name-only -- issues/`, 1843 resolved records) and read the relevant ones back with `git show <sha>^:`. A `git log -i -G` pickaxe over `issues/` for the cited document names was **stopped before it finished**. In a blob:none clone it has to fetch every historical blob (friction note 5). Before I stopped it, it had reached back past 2026-11-26 and found only the unrelated IR-11 records, so the full-text history search is incomplete for older resolved records.

## Checks (B): 10 checked

Each finding went to a fresh checker sub-agent. At most two ran at a time, in two read-only working copies, and each saw only one finding's text, `check.md`, and the repositories at `dev` `fc789981f`, `agents` `97888974d` and pm `de30b2f1`. All verdicts are in `checks.json`.

| #   | Finding                                                    | Verdict                                                                                                                                                                                                                                                                                                                                         | Outcome                         |
| --- | ---------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------- |
| 0   | bootstrap-cache invalidation inputs                        | **holds in part.** Environment holds, as a code divergence: on `dev` the snapshot reuse path does not check env vars the provider reads. Target selection does not hold: the lowered-graph cache is keyed on `selectedActionId`. The env schema exists in pm `spec/Project-Provider-Graph-Protocol.md`, and `agents` adds a `gevHostFact` check | ledger (needs a run)            |
| 1   | function hashes do not prove an unchanged test result      | **holds** (Medium; experimental opt-in flag)                                                                                                                                                                                                                                                                                                    | ledger (needs a run)            |
| 2   | expression-file digest is not the evaluation closure       | **already fixed or specified.** Owner decision 2026-10-14 makes expressionFile uses uncacheable until M19, and `agents` `e8e0943f2` implements it                                                                                                                                                                                               | not filed; doc correction below |
| 3   | private classification has no authority apart from routing | **does not hold.** pm `spec/Workspace-And-Develop-Mode.md`: "treats a repo no layer declares as private-only", the server checks labels only, and `t_unrouted_private_repo_refuses_loudly.nim` covers it                                                                                                                                        | not filed; doc correction below |
| 4   | name-only lookup loses the resolved identity               | **does not hold.** `repro_home_apply/plan.nim`: "Deduplicate by package id", so two versions of one name are never realized together on this path                                                                                                                                                                                               | not filed                       |
| 5   | exact restoration lacks a backend bootstrap                | **holds** (Medium)                                                                                                                                                                                                                                                                                                                              | **filed `open`**                |
| 6   | transitive library binding unspecified                     | **holds in part.** The direct-only join is real. The per-ELF RUNPATH part does not apply, since home launchers are LD_LIBRARY_PATH scripts. Medium                                                                                                                                                                                              | ledger (needs a run)            |
| 7   | README and manual define incompatible DSL contracts        | **holds** (STALE, Medium; the manual is the stale side)                                                                                                                                                                                                                                                                                         | **filed `open`**                |
| 8   | Windows launcher does not configure the launched exe       | **holds in part.** The text is wrong; shipped code works around it with a PATH prepend. **Duplicate** of `2026-11-12-the-windows-launcher-dll-search-settings-never-reach-the-program-it-launches.md`                                                                                                                                           | evidence added to that record   |
| 9   | Mode 3 promises test discovery that Rust/Go/Zig lack       | **holds in part, below the bar.** The contradiction is real. Zero-test behaviour is specified (pm `spec/CLI/test.md`: `unknown_target`, exit 2)                                                                                                                                                                                                 | not filed; doc correction below |

**Counts:** 10 checked · 3 held · 4 held in part · 2 rejected (f3: a governing spec, code and a test define the authority; f4: the trigger cannot occur because the plan deduplicates by package id) · 1 already fixed or specified (f2) · 1 duplicate (f8) · 0 filed provisional · 2 filed `open` · 0 specs changed · 0 plans filed · 3 waiting in the ledger (f0, f1, f6).

**Precision:** held / checked = 3/10 = **0.30**. Counting held in part, 7/10 = 0.70. The checkers lowered every finding they kept from High to Medium or below.

## Records filed and confirmed (C, D)

All are in `reprobuild-pm` on `latest`, pushed in one push (`6982fe4d..e6b58bf5`). `git ls-remote` equals the local HEAD, `e6b58bf5`. No gate or hook refused it, and there were no managed hooks.

| Commit     | Record                                                                                                                                                               | Status                  |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------- |
| `096fa242` | `issues/2026-11-29-the-user-manual-dsl-reference-puts-compilers-in-builddeps-and-uses-a-servicedeps-section-the-dsl-does-not-have.md` (f7)                           | `open`                  |
| `e6b58bf5` | `issues/2026-11-29-the-fresh-machine-restore-procedure-never-puts-the-personal-lock-backend-on-the-new-machine.md` (f5)                                              | `open`                  |
| `b1618167` | evidence and a "texts to correct" entry added to `issues/2026-11-12-the-windows-launcher-dll-search-settings-never-reach-the-program-it-launches.md` (f8, duplicate) | unchanged (provisional) |

Both new records are filed `open` because a comparison demonstrates them, and each carries its commands and output under Evidence:

- **f7:** `git grep` shows that `serviceDeps` and `protoc.compile` occur only in `docs/user-manual.md`. It also shows that `README.md` and `platform.nim`'s `DepKind` assign `nativeBuildDeps` to BUILD-platform tools, while the manual puts the compilers in `buildDeps`.
- **f5:** the guide's two-step restore, compared with the header of the fresh-machine integration test ("the private manifests repo cloned (durable backend reachable)"). A `grep` shows that the guide never says to clone the backend, and `executeWorkspaceSync` has a best-effort `except CatchableError: discard`.

The tracker's word `confirmed` means an adversarial test has failed. No test exists for either finding, so neither record uses it (friction note 2). For f5, the runtime message when the backend is missing was not measured, and the record says so.

## Spec improvement (E): none made. Proposed amendments

Both `open` findings are about **public user docs in `reprobuild`**, not specifications in reprobuild-pm. In each case the ideal design is an owner's choice, so I edited nothing:

1. `reprobuild/docs/user-manual.md` §3: either rewrite it to the README grammar (`nativeBuildDeps` for tools, `buildDeps` for linked libraries, `service <name>:`, `protoc(...)`), or retire the page as pm `spec/User-Documentation-Structure.md` §10 proposes. That document is "Proposed, not approved".
2. `reprobuild/docs/user-guide/workspace-locking.md` §"Restoring a workspace on a new machine": add a step that clones the private manifests repo to the route's `path`, the step the integration test already performs. The alternatives need a decision: a route `url` so that `repro sync` clones the backend itself, and a sync diagnostic, or a refusal, when a routed backend cannot be read.

Corrections below the bar, one list per document, offered to the doc owner:

- `docs/nix-provisioning.md` §"Materialization Receipts": say that expressionFile and mutable local-flake plans are never served from a receipt (decision 2026-10-14). The section is stale on `dev` and `agents`.
- `docs/user-guide/workspace-locking.md` §"Where config files live": say that manifest-layer `visibility` labels classify a repo, and that a repo no layer declares is private-only at pre-push (per pm `spec/Workspace-And-Develop-Mode.md`).
- `docs/user-guide/three-modes.md` §"Mode 3": test discovery comes from the conventions only where the language page says so (not for Rust, Go or Zig).
- `docs/bootstrap-build-graph.md` §"Current Partial Implementations": the lowered-graph key list leaves out `selectedActionId`, `canonicalVariantAssignments` and `extensionSignature`.

## Only a live run or an operator decision can settle

- **Operator:** whether the 10-issue cap counts the 190 existing provisional records. If it does not, file f0, f1 and f6 from `ledger-waiting.json`. Each has quotes, an expected behaviour and a confirmation plan.
- **Operator:** the two proposed amendments above (rewrite or retire the manual; a doc step or a route `url` for the restore).
- **Live run, f5:** `repro sync` on a machine without `~/.repro/personal-manifests`: does it print anything, and does the app repo land on the branch tip?
- **Live run, f0:** whether `origin/agents` records the provider's own `getEnv` reads as `env:<NAME>` host facts. If it does, f0 is fixed and only awaits promotion.
- **Live run, f1:** a module-global edit under `repro watch --ct-incremental`. This needs the CodeTracer recorder. The engine code in codetracer was not examined.
- **Live run, f6:** an A→B→C runtime-library fixture without its own RUNPATH.
- **Windows host, f8:** the existing record's probe, which no one has run yet.

## Side observations (not filed)

- f4 checker: the version part of a runtime-dep constraint (`"glib2 >=2.70"`) is discarded in home apply and never checked against the realized version. When two activities ask for different versions, the first silently wins. This is possibly a low or medium gap of its own.
- The README on `origin/agents` is heavily rewritten, but its DSL block keeps the same dependency sections.

## Files in this directory

`checks.json`, `ledger-waiting.json`, `friction-notes-rbc-b1.md` (6 entries), this `report.md`. The working clones are in the session scratchpad, and nothing was pushed from them except the three reprobuild-pm commits above.
