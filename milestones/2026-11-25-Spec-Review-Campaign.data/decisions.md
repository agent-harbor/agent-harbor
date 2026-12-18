<!-- cspell:ignore thier CPATH uninjectable Homeostate bootevt Cardano recognising -->

<!-- cspell:words Qubes decentralised dockable -->

<!-- cspell:ignore GEID GEIDs -->

<!-- cspell:words capchas -->

<!-- cspell:ignore runquota wslock CTFS debugserver sigaltstack filemap clasess uncapturable -->

<!-- cspell:words uncapturable -->

<!-- cspell:ignore runquota wslock CTFS debugserver sigaltstack filemap clasess -->

# Decisions

Status values: `open` (waiting on the operator), `settled` (decided; names who and
when), `assumed` (the manager proceeded on a default; revisit if wrong).

## Settled

| ID  | Decision                                                                                                                                                                                                                                                                        | Who / when           | Source  |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------- | ------- |
| S1  | The campaign dogfoods the `ah` CLI: `ah bundle` for packing, `ah ask` for reviews. Defects found in agent-harbor are fixed in agent-harbor, not worked around                                                                                                                   | Operator, 2026-11-25 | Session |
| S2  | Order of work: produce bundles, then test the delivery formats with manual `ah ask`, then codify the winners in `ah spec refine` and the higher-level workflows                                                                                                                 | Operator, 2026-11-25 | Session |
| S3  | Delivery formats under test: one packed file (repomix or `ah bundle`), separate attached files, a zip the reviewer unpacks. Oversized bundles are a risk to measure, not a goal                                                                                                 | Operator, 2026-11-25 | Session |
| S4  | Findings go through the provisional-issue process. The guide and prompts in `ah-lib/` are drafts that this campaign is meant to improve                                                                                                                                         | Operator, 2026-11-25 | Session |
| S5  | Guide improvements stay **project-agnostic**: agent-harbor users apply them to their own projects. No metacraft or agent-harbor specifics in `ah-lib/guides/`                                                                                                                   | Operator, 2026-11-25 | Session |
| S6  | Scope: every spec repository in the workspaces (agent-harbor, platform, runquota, reprobuild, vivafolio, grip, gosti, io-mon, codetracer, blocksense, infra, policies, ...)                                                                                                     | Operator, 2026-11-25 | Session |
| S7  | Only `--deep-think` (alias `--pro`) reviews are reliable. Nothing weaker is run by anyone: no plain `ah ask`, no `--instant`, no `--deep-research`. Answers from another modality are discarded and re-run                                                                      | Operator, 2026-11-25 | Session |
| S8  | Work may run on other hosts, and sessions may be sent to fix the defects the campaign finds, in parallel: they do not block progress. Findings are filed in the repository that owns the spec: its own `issues/` folder or its `-pm` repository, depending on the repository    | Operator, 2026-11-26 | Session |
| S9  | `ah ask` takes very little CPU and memory, so review sessions are placed by where an authenticated browser profile is, not by spare capacity                                                                                                                                    | Operator, 2026-11-26 | Session |
| S10 | The review waves come before the guide improvements: the guide and prompts are changed from the experience of running them. During the waves they are followed as written and every failure is logged, not fixed in place                                                       | Operator, 2026-11-26 | Session |
| S11 | Use the agents landing queue for the campaign's fix branches: the pilot has worked well, so its use is ramped up. Branches that must land are registered; branches that must not land yet (the `Proposed` attachments amendment, `feat/ask-real-attachments`) stay unregistered | Operator, 2026-11-26 | Session |

## Open

| ID  | Question                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Why it matters                                                                                                                                         | Manager's default until answered                                                                                           |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------- |
| D1  | **Where may the campaign record live?** `agent-harbor/agent-harbor` is `INTERNAL` on GitHub and the cluster files list private specification repositories (metacraft, blocksense, grip). Is an internal repository an acceptable home, or should the data live in a private repository?                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | The publication boundary: public documentation must not cite private specs, and the agent-harbor repository publishes a subset (`agent-harbor-public`) | Commit locally on the branch `campaign/spec-review-fleet`. Push nothing until answered                                     |
| D2  | **Oversized ledger-style files** (single milestone/status files of 130K-1.1M tokens: three in codetracer, several in reprobuild, the infra production-readiness log, grip milestone logs): skip them, or build a section-level splitter?                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | A splitter is real tool work and tests `ah bundle`, but these are status documents, not specs                                                          | Skip. Record each skipped file in `master-table.md`                                                                        |
| D3  | **Which checkout is authoritative for the metacraft group?** `~/m/dev` has the live clones; `~/metacraft` is a stale August copy                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | Cluster paths must resolve in the checkout the reviews read                                                                                            | `~/m/dev`                                                                                                                  |
| D4  | **Which host runs browser-driven reviews?** `ah ask` needs an authenticated ChatGPT and Gemini browser profile                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Executor table                                                                                                                                         | The operator's workstation, one review at a time                                                                           |
| D5  | **Provisional-issue bounds for a campaign this size**: `fleet.balance.hunt.max-unconfirmed` defaults to 10 and `max-awaiting-decision` stops a spec-review campaign at the bound                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | A hundred clusters will hit the bound at once                                                                                                          | Run per-repo-group campaigns with the default and log each time the bound stops work (friction)                            |
| D6  | **Who approves spec amendments?** The governing rule is that an agent cannot approve a spec and "Approved" must name a person. M5 and M6 will amend `Spec-Writing.md`, `CLI/ai-workflow.md`, `Issue-Hunting-Campaigns.md`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | M6 cannot land without it                                                                                                                              | Amendments are proposed as drafts with status `Proposed`; nothing is marked approved                                       |
| D7  | **Where are the `ah-mon` specs?** No repository of that name exists in `~/m/dev/repos/`. Could be `io-mon`, `wslock-io-mon` or an agent-harbor subtree                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Coverage                                                                                                                                               | Cluster `io-mon` and `wslock-io-mon`; ask the operator                                                                     |
| D8  | **An open-source-side `Architecture-Map.md`** does not exist for agent-harbor; clusters use `Glossary.md` plus `Superseded-Models.md` as the primer. Write one before the first agent-harbor wave?                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | The platform clusters have a map and are reviewed better for it                                                                                        | Defer: record as an issue, use the weaker primer, and flag the difference when scoring                                     |
| D9  | **Review spend**: ChatGPT Pro and Gemini Deep Think subscriptions have usage limits. How many submissions per day may the campaign use?                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Wave sizing                                                                                                                                            | Assume a small daily budget, record each submission in the ledger                                                          |
| D10 | **May `ah ask` get native multi-file and zip upload** (a `Proposed` amendment to `specs/CLI/ai-workflow.md` plus code, on a feature branch, nothing landed until approved)? Without it the `files` and `zip` formats (S3) cannot be tested through `ah ask`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | An agent cannot approve a spec; the work widens what `ah ask` does                                                                                     | Prototype on the branch `feat/ask-real-attachments` in the arch workspace; do not land                                     |
| D11 | **The review prompt's Role line** says "multi-tenant cloud platform" (kept verbatim from `Review-Methodology.md`) but runquota and the reprobuild store are not platforms. Keep verbatim, or use a neutral line for every cluster?                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Fidelity to the proven template versus a role that fits the material                                                                                   | Keep verbatim for the experiment so only the delivery format varies; revisit in M6                                         |
| D12 | **Which host and browser profile** run the ChatGPT and Gemini reviews? The survey recommends this workstation (m4), one session per profile, starting with one ChatGPT and one Gemini profile                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | Entitlement to Pro Extended and Deep Think is per account and unknown                                                                                  | m4; profiles to be chosen by a live entitlement probe once D9 is answered                                                  |
| D13 | **May the `RQ` P-assembly (join) script and the flat-name generator be used** for the experiment? They are campaign-side code, and the plan's rule is to fix a tool's defect where it lives (`ah bundle` splitting and joining belongs in M6). Until answered, the cells that need them wait                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | The campaign rule against campaign-only scripts that compensate for a tool                                                                             | Allowed only for the experiment's inputs and listed as an M6 requirement for `ah bundle`                                   |
| D14 | **Thirteen questions from the `ah ask` attachments prototype** (branch `feat/ask-real-attachments`, spec amendment `Proposed`, nothing landed): the flag name (`--upload`), ChatGPT `max-files` and `accept-zip` defaults, providers that refuse `--upload`, the typed-question length limit, whether `--deep-think` should raise the 120 s default timeout, what to do with Gemini `--incognito`, uploads in ChatGPT temporary chat, a strict exactly-once rule for Gemini duplicates, and (new) how symlinks are attached, whether every check must run before the send, a byte stand-in for ChatGPT's token cap, and whether `-v` should print the typed message text itself and not only its digest. Full text and the author's conservative defaults: `experiment/attachments-questions.md`                                                                       | An agent cannot approve a spec change; these are the choices inside it                                                                                 | Keep the conservative readings; land nothing until D10 and D14 are answered                                                |
| D15 | **The review prompt lacks the lenses `Spec-Writing.md` requires.** `Spec-Writing.md` says external-review prompts carry the frame-challenge, is-this-the-right-design, red-team and scale lenses; the verbatim template in `platform/specs/Review-Methodology.md` (four lenses: gaps, feasibility, domain correctness, security) has none, so the prompts and the convergence gate's frame-challenge clause do not line up. Keep the verbatim template for the experiment (so only the delivery varies) and add the missing lenses as an extra round type, or amend the template?                                                                                                                                                                                                                                                                                      | Convergence cannot be certified without a frame-challenge lens that returns empty (gate clause 3)                                                      | Keep verbatim for the experiment and wave 1; run a frame-challenge round as a separate prompt before any convergence claim |
| D16 | **Experiment pilot and size ladder after resolving at mainline** (`experiment/sizes-v2.md`). The reprobuild pilot `rb-store-and-local-caching` is 149K review tokens at mainline (173K as received), so the manager replaced it with `rb-test-edges-daemons-and-resources` (96K review, 120K input; runner-up `rb-provider-protocols-and-composition`). A 50K/150K/400K ladder cannot be built on a pilot with a 24K primer, so the protocol now runs a pilot-based ladder RS 120K / LD2 239K / LD3 454K (one repository); the literal 50K/150K/400K ladder is checked by `ladder_check.py --ladder literal` but needs 4 more submissions (47) and its top rung is 20% over band. Also open: keep or cut the two LD3 Gemini cells (LD2 already exceeds Gemini's window), and the probe file count 13 vs 15. Approve the pilot-based ladder, or choose the literal one? | These are experiment design choices, not product specs, but they change the evidence the delivery decision rests on                                    | Run the pilot-based ladder with the proposed pilot; keep the literal ladder as an optional extension                       |

## Operator answers, 2026-11-27

Given in answer to four questions; the table rows above are not rewritten (this file is append-only), these entries supersede them.

| ID      | Answer (operator's words quoted)                                                                                                                                                                               | Effect                                                                                                                                                                                                                                                                                                                                            |
| ------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| D9      | "No limit. We may hit the provider limit. We should use all accounts"                                                                                                                                          | Settled: no daily cap. Use every authenticated account; a provider limit is a stop condition for that account, logged in the ledger, not an error. The approval file `experiment/SUBMISSIONS-APPROVED` still does not exist and is created only by the operator; it needs a person's name and a budget (write "unlimited" if that is the intent). |
| D12     | "m4 ideally, if all profiles are fully authenticated. I can assist with the logins. m1-mini where I work has the most complete and up-to-date logins, but ... builds and test executions should not run there" | Settled with a precondition: run on m4 once every profile is authenticated (operator assists with logins). Reviews only on m1-mini if needed; never builds or tests there. Findings that need confirmation are filed as provisional issues and scheduled for confirmation on other machines.                                                      |
| D13     | "Allow for the experiment only"                                                                                                                                                                                | Settled: the join and flat-name scripts may be used for the experiment's inputs only; both go on the `ah bundle` requirements list (M6).                                                                                                                                                                                                          |
| D10/D14 | "Are you sure about this? I think I've seen ah ask doing proper attachments ... we need proper 'attach-through-the-webui' support for sending zips indeed. If the code works, I do approve it"                 | Conditional approval of native upload for `ah ask`: the condition (the code works against the real services) is NOT yet met, only offline fixtures passed. The amendment stays `Proposed` and unlanded until a live run shows it works; then the operator confirms. The 13 questions remain recorded.                                             |

Correction to the manager's earlier statement that `ah ask` "only concatenates attached files". More exactly (`experiment/service-limits.md` section 2.1): `-f/--file` concatenates text, and any prompt over 12,000 characters is then sent as ONE attachment, a pasted-text chip on ChatGPT and a generated `review.md` upload on Gemini. So large single-blob attachments work today; separate files and zips do not.

## D17 Gemini memory stays on (operator, 2026-11-28)

The operator waived the protocol's rule 2 ("Gemini memory off, then the `PR-M-GM` marker test"): "We don't need to turn off Gemini's memory. I'll clean up later if necessary." The browser profiles on m4 already hold valid Gemini logins.

- Effect: `experiment/gemini-isolation.txt` records `memory-setting: on (operator-waived)`; `run_cell.py` accepts that and needs no marker fields (120 tests, mutation-checked).
- Cost the operator accepted: with memory on, an earlier review or a planted defect could colour a later Gemini answer, so Gemini cells are less independent than ChatGPT cells. Every scored Gemini cell carries this confounder note, and a Gemini-versus-ChatGPT comparison is read with it.
- `PR-M-GM` is optional now. It can still run, only to measure carry-over; its result is not a precondition.

## S12 The review loop (operator, 2026-11-28)

"In general, we aim to confirm, improve the spec (the spec should describe only the ideal design of the products, see our spec writing guides in agent harbor's ah-lib), produce issues or milestones plans for the fix (these describe how we get from the current state to the desired state) and then we can repeat the review on the improved spec (without mentioning the previous version - clean state reviews tend to produce better results). Confirmation is a critical step before updating the specs. The implementation work can also be started once the plans are in place, but it's less crucial." Also: "You can also fan out the confirmation of the findings across the fleet to keep something like a pipeline going."

- Order per finding: confirm (checker, then confirmer where a test can show it) -> improve the spec (ideal design only, never a history of the old text) -> issue or milestones plan for the gap from today's state -> optional implementation -> a clean-state re-review of the improved spec.
- Nothing edits a spec before the finding is confirmed.
- Re-review prompts never mention earlier rounds or findings (the first-round prompts already follow this; `make_prompts.py` refuses priming words).
- Confirmation is fanned out over fleet hosts as reviews finish: `tools/make_filing_packages.py` cuts per-project batches, each batch is one fleet session (briefs in `experiment/filing-briefs/`).
- The unconfirmed-issue bound (guide default 10 per project) still applies to what is filed as `provisional` at once; findings beyond it wait in the batch's `deferred` list.

## 2026-11-29 Operator rules from chat (round 2)

- **Bundles are packed from the latest spec text.** A review of a stale spec is an operational defect.
  For repositories that keep their specs in-repo and have an `agents` branch, bundles are packed from
  `agents` (`make_round2_table.py` `preferred_branch`, which picks `agents` unless the mainline holds
  commits it lacks). Round 1 packed agent-harbor and platform from `dev`, 8,315 commits behind
  `agents`, so those 26 clusters are re-reviewed in round 2 (wave 2, `~/spec-review-run-r2b`).
- **Spec fixes do not inflate specs.** When the right behaviour is already sufficiently described, a
  reviewer's miss is not a defect of the spec: no extra explanation, pointers or restatements. Follow
  the spec-writing guides. A fix pass does check for DRY violations, which can trip a reviewer.
  Confirmation brief Stage E amended accordingly; verdict subtypes `already specified: reviewer miss`
  and `already specified: spec lags code`.
- **Reviews time out after one hour by default and retry up to twice** (operator, 2026-11-29: ChatGPT
  times out in the browser; `run_round.py` defaults 3600 s and 3 attempts).
- **Every spec fix records its implementation obligation** (operator, 2026-11-29). The spec shows only the
  ideal design; an issue or milestones file records the gap to it. Confirmation brief Stage E amended: each
  spec commit names its gap record, or the evidence that none is needed. An audit of the existing
  spec commits against this rule is pending (reports of 2026-11-28/29 often wrote `Plans filed: 0`,
  with the gap inside an issue record, and some name no gap record at all).
- **Landing hold on `agents`** (operator via main-manager, 2026-11-29): no direct push to the `agents` branch of agent-harbor or platform until the consolidated landing (land-queue3@agent-upgrades) reports its SHA. Campaign sessions commit locally and report SHAs under `pending push to agents`; the manager pushes after the landing. The campaign branches `bundle-m6@spec-review` and `attach-feature@spec-review` stay unregistered.
- **Landing hold lifted** (operator via main-manager, 2026-11-29 ~20:40): the consolidated landing is on `agents` at `be610611c7`. The 32 commits held in session clones are being landed by three fleet sessions (`land-b001`, `land-b002`, `land-b003`): agent-harbor clones through a registered branch in the landing queue, platform clones by direct fast-forward push. Confirmation sessions land normally again.
- **Pin testable behaviour with a strict expected-failure test** (operator, 2026-11-29). Whenever a gap record
  describes observable behaviour of an implementation that a test can exercise, the confirmation session adds a
  strict expected-failure test in the owning repository (an unexpected pass turns CI red, so the fix flips it and
  an accidental fix is noticed), or a `provisional/<property>` branch where the framework has no such marker.
  The rule is not universal: a fix that is only a document edit (a contradiction, a missing name, process text)
  gets no test, and the report says `no test: <reason>`. Mechanism: `ah-lib/guides/Provisional-Issues.md`.
- **Pilot results for pinning gap records with failing tests** (2026-11-29, `experiment/pilot-report-pilot-io.md`,
  `pilot-report-pilot-nsg.md`). Nim's `std/unittest` has no expected-failure marker. the shared-memory set library built a 75-line
  strict in-suite marker (`tests/expected_failure.nim`: `expectedFailure` plus `checkFixed`; green while the defect is
  present, red with `UNEXPECTED PASS` once fixed), checked non-vacuous by mutation, and landed three tests on `agents`.
  io-mon has no marker and CI that runs only on `main`/`dev`/`stable`, so its four tests went to
  `provisional/<property>` branches that nothing runs yet; two records got `no test: <reason>` (no seam inside a
  sweep; the stated test cannot fail at head) and one waits on an owner decision. Next: port the strict marker to
  io-mon (tests in suite, branches retired) and to reprobuild, then scale to the testable reprobuild records.
- **Failing-test pass, stage 2** (2026-11-29, `experiment/test-report-tests-io.md`, `test-report-tests-rb.md`).
  io-mon: the strict marker was ported (80 lines, self-tested, section in `tests/README.md`), four tests are in the
  suite on `agents`, the four `provisional/<property>` branches are deleted. reprobuild: its existing `xfail` option
  only relabels history and turns nothing red, so it was not used; the marker was ported with one compile
  difference for the Nim fork, and one test landed. Of the 15 testable reprobuild-pm records most belong to other
  repositories (io-mon, the shared-memory set library, nim-shm-lease, reproos); one reprobuild record waits on an owner decision.
- **Fleet-wide hold on the reprobuild agents branch** (main-manager, 2026-11-30 00:11 to 00:56 m4 time): no session pushes to the `agents` branch of the reprobuild repository so that a macOS binding can land its fast-forward. The seven running campaign sessions were told; they commit locally and list SHAs under `pending push to reprobuild agents`. Agent Harbor and other repositories are not affected.
- **Failing-test pass, stage 3 done** (2026-11-30, `experiment/test-report-tests-misc.md`): strict expected-failure
  tests exist for the testable records of reproos (Python `expectedFailure`), agent-harbor (Rust `should_panic`
  with the failure reason pinned), the devops modules (Python and a NixOS VM test) and nim-shm-lease (the Nim
  marker). One record got `no test` because the fix must add the interface a test would assert on. The ros-b1 test
  was not flipped as briefed: the existing test asserts a correct refusal, so a separate test was added.
- **Heavy-build lock rule updated** (main-manager, 2026-11-30, dotfiles `26fc3dc`): one step per hold, at most 90 minutes (`flock ~/.promote-heavy.lock timeout 90m <one step>`); changed-file-only commits and pushes take no lock; whole-workspace hooks do and are never made light with `--no-verify`. Added to the confirmation brief; the running session (`r10mc`, docs only) was told.

## 2026-11-30: confirm the whole deferred backlog, most severe first (operator)

The operator: confirming only 10 findings per batch is wasteful; the full backlog is in scope, ordered
by severity. The filing bound (10 unconfirmed issues per project) limits records, not checks or spec edits.
`tools/make_deferred_batches.py` builds 118 batches of at most 30 findings (2,860 unchecked findings, newest
round per cluster, duplicates of checked findings dropped) under `~/spec-review-run-deferred`, ordered
CRITICAL and HIGH (64 batches), MEDIUM (41), then the rest (13). `tools/deferred_driver.py` launches them on
the three bare hosts (at most 9 sessions at once, 2 per project) and collects reports. Holds get their spec
edit and gap plan eagerly; policy choices go to the question broker (`experiment/filing-briefs/question-broker.md`).

## 2026-11-30: operator answers through the question broker (`questions/`)

- 2026-11-30 — Q-001: the bound of unconfirmed provisional issues is tracked **per reviewed bundle**; it stops a further review of a bundle while that bundle's earlier findings are being addressed, and does not cap filing (operator: "they should be tracked per bundle, because this is what ends up being reviewed"). Supersedes the per-tracker readings (D5; Q-008 and Q-010 reopened).
- 2026-11-30 — Q-002: the ~17 design-level `Proposed` spec commits do not stand as reported; each goes to the operator, presented as a short situation with the personas or components involved. That presentation technique is filed as manager guidance in the dotfiles guide and in ah-lib.
- 2026-11-30 — Q-003: a spec keeps only a status marker and a link to the record of the gap; narrative about today's behaviour moves into the record (owners sweep at their next edit).
- 2026-11-30 — Q-511: no bulk approval for the ~55 single-record owner decisions (codetracer-specs, reprobuild-specs, RunQuota); each is asked one by one.
- 2026-11-30 — Q-501: RunQuota keeps running leases in a shared-memory file with its own lifetime; the record layout is a versioned contract kept across upgrades (the operator's own design).
- 2026-11-30 — Q-503: hostile actions or same-user code are a documented limit of the `trusted` profile and are closed in `hardened` (M8), one rule for about ten reprobuild records.
- 2026-11-30 — Q-502: a non-administrator's host-wide RunQuota query returns aggregates only; rows go to their owner or an administrator.
- 2026-11-30 — Q-004: agent-harbor issue records move to `agent-harbor-pm/issues/` (no in-repo deviation); the move gets its own plan.
- 2026-11-30 — Q-702: agent-harbor `dfb3bd39fc` and `5912521ce` (tenant-move deletion) stand as written.
- 2026-11-30 — Q-712: codetracer-specs `f943fed8` and `09befce6` (CTFS follow reader) stand as written.
- 2026-11-30 — Q-013: `~/ah/dev` records the default project set (`repro ws enable --default`) so its pushes pass the pre-push gate.
- 2026-11-30 — Q-014 (D1 settled): the campaign record lands on agent-harbor `agents`; `milestones/*.data` is outside the published `agent-harbor-public` subset.
- 2026-11-30 — Q-101: schema flattens are allowed only in development; a production database is never flattened and moves only by forward migrations (operator: "Once we reach production, the practice should be outlawed").
- 2026-11-30 — Q-301, Q-705: a failed billing close holds the organization purge; platform `c9ec5c2` (erasure drives the deletion saga) stands.
- 2026-11-30 — Q-619: On macOS, lease teardown kills every process identity (pid and start time) recorded by io-mon's process-tree ledger and census, whatever its process group or session, and the teardown proof checks that no recorded identity remains. Group signalling alone no longer counts as proof on macOS.
- 2026-11-30 — Q-629: reprobuild build-body bindings are private by default; only bindings marked for export are reachable and enter the interface artifact, and consumers resolve against the generated interface stub, so a private rename no longer rebuilds consumers.
- 2026-11-30 — Q-635: A ReproOS generation update is one transaction: prepared → pending-boot → confirmed, a bounded number of boot attempts before falling back to the last confirmed generation, B sealed alongside A before the switch, and one-way migrations setting a rollback floor.
- 2026-11-30 — Q-615: an io-mon-monitored process that dies by a signal grades the capture incomplete (event loss); accepted cost: lost cache hits for tools that kill their helpers, and battery D run A's expectation changes.
- 2026-11-30 — Q-616: io-mon Lossless Event Capture M4 (macOS) and M5 (Windows) become the next priority (operator: "We need to build the same shared memory model on Windows and macOS ASAP"); no interim grading change.
- 2026-11-30 — Q-638: reprobuild D8 is closed by code (privilege split, ramfs secrets sink), not accepted.
- 2026-11-30 — Q-670: every supervising RunQuota client (engine, `run`, `acquire`) sub-leases under `RUNQUOTA_PARENT_LEASE`.
- 2026-11-30 — Q-618: reprobuild stamps each action's start and skips a record whose inputs changed during the run; knob `input-stability = off | check | strict`, default `check`.
- 2026-11-30 — Q-631: staged data stores and the multi-store cut are a ReproOS substrate that Remix cites.
- 2026-11-30 — Q-608: CodeTracer pipe-read ordering finding rejected: replay serves recorded read data (operator); reads stay unordered.
- 2026-11-30 — Q-105: scheduled-task operations are gated by new grants `scheduled_task.read` and `scheduled_task.admin`, plus team membership.
- 2026-11-30 — Q-858: CodeTracer local debug endpoints authenticate their client (per-run DAP token; debugserver on a 0600 Unix socket).
- 2026-11-30 — Q-861: refused Boundary Ingest requests expire with the site key's `retention_days`; also answers the 2026-10-27 codetracer-pm record.
- 2026-11-30 — Q-905: io-mon issues context-sensitive trapped calls (signal mask, sigaltstack, self-signal, interruptible) from a resume stub in the program's own context.
- 2026-11-30 — Q-906: the Windows injector owns a parked child through a kill-on-close park job.
- 2026-11-30 — Q-801: in remote mode a session waiting out a limit with no permitted alternate is parked `Dormant` by the device and resumed at the reset (RAR-AREQ8).
- 2026-11-30 — Q-805: `--auto-answer none` consents to nothing, not even `continue`; a new value (name proposed: `continue`) permits only `continue` (operator: "none consents to nothing").
- 2026-11-30 — Q-806: an `ah ask` consultation inside a recorded session is visible to the session's audience.
- 2026-11-30 — Q-807: `oracle-consensus` without a quorum follows a configurable strategy (retry, alert, or a human fallback that races the forks and is withdrawn if they settle first); knob name and default proposed.
- 2026-11-30 — Q-008: a bundle's records waiting on a decision count toward its per-bundle bound.
- 2026-11-30 — Q-940: a proxied turn without a usage report is charged an estimate from the request, kept as `usage_unknown` and counted against the caps.
- 2026-11-30 — Q-951: daemon development uses a root-owned copy per worktree; refreshing it takes interactive sudo; only sessions working on the daemon get broader sudo rights.
- 2026-11-30 — Q-967: ReproOS anti-replay records live in their own forward-only subvolume outside root snapshots.
- 2026-11-30 — Q-968: the remote Anywhere acknowledgement covers the projected service-transition plan; a differing live plan needs a second acknowledgement.
- 2026-11-30 — Q-953: a compromised evidence shipper's selective drops are detected by per-host evidence sequence numbers (gap, reuse, unacknowledged).
- 2026-11-30 — Q-936: publication of a pinned sibling is judged against the team audience of the push: the workspace metadata models which teams read which repositories (overlapping sets, developers in several teams); siblings must sit on remotes the pushed repo's teams can read. A design for the reprobuild-pm spec owner; two sub-choices pending.
- 2026-11-30 — Q-939: the ReproOS `development` activity puts only administrators in the `docker` group.
- 2026-11-30 — Q-947: an unrecorded macOS counter read hard-fails in replay (MCR §8).
- 2026-11-30 — Q-960: RunQuota observation sends use a bounded queue of whole frames, dropping and counting on overflow.
- 2026-11-30 — Q-964: the task page activity feed keeps an in-session search.
- 2026-11-30 — Q-938: a ReproOS image names a credential file read at activation (NixOS `hashedPasswordFile` model); no password hash enters a build or generation.
- 2026-11-30 — Q-936a: when teams use different remotes for one repository, each team resolves the lock identity through its own url-prefix map, and the gate checks one remote per team.
- 2026-11-30 — Q-936b: a push to a remote the team metadata does not describe is not gated for sibling publication (a notice, never a refusal).
- 2026-11-30 — Q-971: a 403 suspends the enrolled workspace file's trust on that machine until the server serves the caller again.
- 2026-11-30 — Q-979: the shipped `filemap.bin` layout is version 2; the CKF-3 layout is version 3.
- 2026-11-30 — Q-946: the recorded program is cooperative; integrity against a hostile program is not an in-process recorder property.
- 2026-11-30 — Q-992: the partner pricing floor is absolute; no commission-funded promotion takes the bundle below it.
- 2026-11-30 — Q-995: SLA targets run from the ticket's receipt; a ticket counts as at most one SLA miss.
- 2026-11-30 — Q-934: an approval binds the exact target it approved.
- 2026-11-30 — Q-935: a proposal's receipt is readable only by the bound session and the deciders.
- 2026-11-30 — Q-937: the PostgreSQL deployment promises real PITR (physical base backups plus WAL).
- 2026-11-30 — Q-941: a source restricted to some LLM accounts confines the session's other egress by default, with an audited per-grant opt-out.
- 2026-11-30 — Q-943: a recorder snapshot is optional: a barrier some live thread cannot reach is released and the snapshot recorded as unavailable.
- 2026-11-30 — Q-948: a departed member's public badge keeps counting their work in the organization they left.
- 2026-11-30 — Q-945: shared memory with an unrecorded writer is settled by a new MCR spec on shared-memory recording (the rr paper's techniques plus CodeTracer's own, with guidelines for MCR agents), which reconciles MCR-Joint-Replay § 2.3 and XW-3.
- 2026-11-30 — Q-950: a registered command's SDK token reaches only its own lineage.
- 2026-11-30 — Q-952: a multi-tenant Manager's long-lived ACP host runs on the tenant's executor with a server relay, built now; never on a multi-tenant server.
- 2026-11-30 — Q-954: an add-on agent that lost its sequence floor re-establishes it before applying anything.
- 2026-11-30 — Q-955: a push that relaxes policy is rejected when the gateway cannot refresh its ratchet anchor.
- 2026-11-30 — Q-957: an undecodable correlation marker is skipped (and recorded); the index does not freeze.
- 2026-11-30 — Q-959: RunQuota measures memory on the most accurate basis each platform offers (cgroup or PSS on Linux, `phys_footprint` on macOS, Windows chosen by the implementer); never RSS sums.
- 2026-11-30 — Q-961: lane workflows stay at `@dev`; runs record the resolved workflow commit; a manual rerun can pin the lane revision.

## 2026-11-30: the closed pipeline (operator)

The operator: answers lead to spec edits; spec edits gradually clear a bundle's status, so no work is pending
and the bundle is ready for the next review. Built as `tools/pipeline.py` (state: `~/spec-review-run-pipeline`,
ledger: `ledgers/finding-states.tsv`): every finding has a state (unchecked, checked, awaiting-decision,
edit-pending, provisional, resolved); sessions record outcomes in `resolutions.json`; answered questions are
cut into edit batches (`experiment/filing-briefs/apply-decisions.md`); findings checked without a recorded
outcome go to reconcile sessions (`reconcile.md`); a bundle is ready when nothing is owed and its provisional
count is under the bound (per bundle, Q-001); ready bundles whose text changed form the next round, which is
reviewed, cut into confirmation batches (cap 30) and confirmed, then the loop repeats.

- 2026-11-30 — Q-966: Approve during an inline AREQ edit saves the edit first and approves the card as edited; a failed save approves nothing.
- 2026-11-30 — Q-944: recorder memory lives in a reserved area outside the program state replay recreates; recorders avoid dynamic allocation; recorder-internal allocations outside the area are defects, and the recorder-internal band is retired.
- 2026-11-30 — Q-970: a user gets one ReproOS integration host, shared by their desktop sessions.
- 2026-11-30 — Q-972: the nim-shm-queue downstream lane treats exactly the case-B failure as a machine-checked known failure until case B is decided.
- 2026-11-30 — Q-975 (general principle; the question itself stays open): the operator: "codetracer recordings may contain sensitive information. it's inevitable that they will store credentials and other stuff. we can never close all possible ways for this to happen. We need to store everything that's necessary for replay and we can only potentially tag the recordings with warnings that are surfaced to the user when certain clasess of sensitive information are detected. A team may establish policies regarding the sharing/propagation of such sensitive information which are enforced by our cloud products."
- 2026-11-30 — Q-962: reprobuild records its previous builds' hook bodies and migrates bodies proven older on its own, shell entry included; unknown bodies are still refused; the EVM installer stops passing `--re-anchor`.
- 2026-11-30 — Q-976: the live correlation index keeps a worst-case insert bound (G6) through a keyed hash and a chain cap.
- 2026-11-30 — Q-965: every supported agent's LLM traffic is captured; an uncapturable agent is unsupported; `--no-monitoring` stays a diagnostics mode without source facts.
- 2026-11-30 — Q-987: captcha caps can be set per organization and per user, both enforced in one server ledger (operator: "I think agent harbor should support both per-org caps and per-user caps"); the overcharge suspension is the drafter's proposal.
- 2026-11-30 — Q-987 widened: every spend or usage cap Agent Harbor offers (model spend, captcha, compute and so on) can be set per organization and per user, both enforced on the server (operator: "the caps are not just for capchas. I meant for most kind of caps").
- 2026-11-30 — Q-977: the recording stores fine-grained steps as ordinary steps; whether "Next" moves by line or within a line is a replay-engine movement policy.
- 2026-11-30 — Q-978: a reader never declares a writer dead while its process exists; liveness by process identity, never by heartbeat age alone; writers self-fence before each seal (protocol details for the spec owner).
- 2026-11-30 — Q-1203: a hosted CodeTracer session stays alive while a visible tab has recent input; idle or hidden tabs suspend it after a configurable idle budget.
- 2026-12-01 — Q-969: ReproOS specs name only the requirements and contracts an agentic harness must meet; Agent Harbor is the default harness and implements them (workspaces, LLM proxy, sandbox); ReproOS duplicates none of those duties and gets no host-mediated egress.
- 2026-12-01 — Q-988: the relaunch watchdog restarts a supervisor after any exit while the campaign is incomplete.
- 2026-12-01 — Q-985, Q-985a: a rename naming the same object transfers automatically ("moved"); `moved from <old path>` and a kept `@id` trigger the resource type's efficient move operation instead of destroy-then-create, across the DSL.
- 2026-12-01 — Q-1051: the composer shows no launch receipt line; launching opens tabs, and a multi-agent launch opens one composite tab with each session as a sub-tab.
- 2026-12-01 — Q-1053: with a fleet server unreadable, the empty-inbox statement names the unread server.
- 2026-12-01 — Q-1055: the P3 layout gate also judges the `panel` size.
- 2026-12-01 — Q-975 (partial; the question stays open on bundling): a content hash per source path is recorded at capture, and a missing source is loaded from disk only on a hash match, never written into the container.
- 2026-12-01 — Q-1052: the GPUI window and the terminal control-center tab scroll and draw the whole launch form like the web; the fold, the held overview and the D75/D84 layout-judge allowances are retired.
- 2026-12-01 — Q-1054: a session belongs to the branch it works on (its workspace and branch decide), not to `planId` or `sessionIds`; the codetracer-pm Agent Harbor front-end design follows WHOME-AREQ2 (Active Branches) instead of Initiatives.
- 2026-12-01 — Q-975: a missing trace source is loaded from disk only when its content matches a hash recorded at capture, and replay never writes it into the container; completion before upload stays with `ct-mcr/export.md`.
- 2026-12-01 — Q-989: an import inserts row by row in one transaction; refused rows are skipped and counted, foreign keys checked immediately, the original kept in quarantine.
- 2026-12-01 — Q-1057: a typed sudo password is cleared once the action it was typed for is sent.
- 2026-12-01 — Q-1058: DeepReview becomes offering C8, worded after codetracer.com where the site covers it.
- 2026-12-01 — Standing rule (operator, Q-1058): the live codetracer.com site is more vetted than the marketing and website specs; sessions editing them compare with the live site and lean toward it, without resetting the specs to the implementation, and record every difference.
- 2026-12-01 — Q-1058 correction: DeepReview is a CodeTracer offering (C8 in CodeTracer's offering map), not an Agent Harbor one (operator: "Deep Review is a CodeTracer feature btw, now Agent Harbor's feature"; "now" read as "not", pending confirmation).
- 2026-12-01 — Q-1060: a session paused at a budget cap resumes by itself once no cap blocks it; no approval needed.
- 2026-12-01 — Q-1062: the hosted Admin Console runs the SSR build and works without JavaScript.
- 2026-12-01 — Q-1063: paid tiers get admission caps on new metered spend, settable per organization and per user.
- 2026-12-01 — Q-1064: the org-switch token epoch is kept per tenant, created on first use.
- 2026-12-01 — Q-1065: every resource has an explicit owner chosen at creation, a team or the creator's personal profile, like GitHub; no team-less organization resources; existing no-team rows migrate to their creator's personal profile.
- 2026-12-01 — Q-1066: at a Partner's exit, Schelling Point honours the resold customers' remitted terms.
- 2026-12-01 — Q-1067: a reload sends a tab manifest so every open tab is restored.
- 2026-12-01 — Q-1068: a workflow run stuck on an input-only blocker fails; its budgets can be raised.
- 2026-12-01 — Q-1069: hosted billing alone does not put a SKU in the 20% tier.
- 2026-12-01 — Q-1070: a metered capability in a flat bundle declares its included quantity; overage at no less than Schedule A.
- 2026-12-01 — Q-1071: the no-undercut floor is enforced against the current Schedule A, after an advance notice period to Partners (period proposed by the drafter); whether committed terms keep their price stays open for the spec owner.
- 2026-12-01 — Q-1072: each content item's training regime follows the SKU that served it (per-item attribution); the Partner relays a white-labeled customer's opt-out.
- 2026-12-01 — Q-1074: the `prefix_references` change stays additive (no `user_version` bump now); the residual is stated and the bump folded into the next incompatible schema change.
- 2026-12-01 — Q-1075: a record with undeclared products is never restored, for every restore; peer publishing waives nothing.
- 2026-12-01 — Q-1076: the system shared store is public-only, like Nix's; private realizations go to the per-user store.
- 2026-12-01 — Q-1077: M70 is a sandboxed gate plus a separate real-host qualification the user starts, as built.
- 2026-12-01 — Q-1079: `chain-snapshot@3` with the six facts is introduced at the next full producer re-run.
- 2026-12-01 — Q-1080: search index paths are `/idx/hash/{format}/{gen}/` with a `current.json` pointer, and the same for names.
- 2026-12-01 — Q-1073: the DPA governs a new LLM sub-processor, and a new provider serves no existing SKU configuration until the Partner enables it.
- 2026-12-01 — Q-1082: block suggestions check published coverage; name search gets prefix postings (wording pending a check of the existing spec).
- 2026-12-01 — Q-1083: the anonymous job `GET` returns state only; `acceptedAt` comes in the `POST` response.
- 2026-12-01 — Q-1082 (wording): name search gets edge-prefix postings (`minPrefix` 2, `prefixTopN` 20, in `meta.json`); the spec had none.
- 2026-12-01 — Q-1078: a comparison over truncated input says "equal over the first N bytes", never "equal"; the user can ask for the full comparison and wait for it.
- 2026-12-01 — Q-1084: `--range` defaults to positions in the file; a flag (name proposed) selects GEIDs, merged by synchronization, then GEID.
- 2026-12-01 — Q-1086: `ct record --backend rr|mcr|ttd` is refused for a language with a dedicated recorder.
- 2026-12-01 — Q-1087: Build-Output-Pane §3.14 owns the build-task source rule.
- 2026-12-01 — Q-1082 (wording): name search gets edge-prefix postings (`minPrefix` 2, `prefixTopN` 20, in `meta.json`); the spec had none.
- 2026-12-01 — Q-1078: a comparison over truncated input says "equal over the first N bytes", never "equal"; the user can ask for the full comparison and wait for it.
- 2026-12-01 — Q-1084: `--range` defaults to positions in the file; a flag (name proposed) selects GEIDs, merged by synchronization, then GEID.
- 2026-12-01 — Q-1086: `ct record --backend rr|mcr|ttd` is refused for a language with a dedicated recorder.
- 2026-12-01 — Q-1087: Build-Output-Pane §3.14 owns the build-task source rule.
- 2026-12-01 — Q-1081: on indexable pages, warming starts after the first input; the session confirms the debugger core is versioned, content-addressed and cached immutable (once per version per browser).
- 2026-12-01 — Q-1088: in a multi-language native binary, the entry point's language is `primary`.
- 2026-12-01 — Q-1089: `paths.dat` records state their kind and lengths explicitly; 0x1f never splits a record.
- 2026-12-01 — Q-1090: a snapshot's page stays `/s/<id>`; its immutable bytes live at a separate bundle path.

## 2026-12-01: new ReproOS specs, and questions about new specs come first (operator)

The operator asked for six new ReproOS requirements to be captured in the specs (an Android-based mobile edition
with an agent-driven build loop and a multi-screen dockable shell; the catalog extended to Android and iOS with
desktop-described phone configuration and a user-defined store; personal cloud services from privacy-preserving
ReproOS instances; an install-time hardened mode in the style of QubesOS; Input Magic on by default; groups
connected through the Metacraft VPN or a decentralised VPN). Decision: the catalog covers Android and iOS with
what is practical as cross-OS portability. Rule: questions raised while writing new specs or reviewing them go to
the question broker with higher priority than the review backlog, because the operator wants new specs finalized for
planning sooner. A spec-writing session works from `experiment/filing-briefs/new-specs-reproos.md`; the manager
turns the new files into review bundles afterwards.

- 2026-12-01 — Q-1091: the agentic design campaign has a hard cap on review rounds and cost, beside its stall rule.
- 2026-12-01 — Q-1092: with no operator-latency samples, the Manager's autonomy class is Moderate.
- 2026-12-01 — Q-1093: `:external_prereqs:` gates milestone admission; the scheduler and `ah milestone check` enforce it.
- 2026-12-01 — Q-1094: reopening a milestone notifies its dependents and returns its own verification to pending.
- 2026-12-01 — Q-1300: ReproOS v1 is the desktop edition; the other new capabilities follow in order (sent to spec-writing-d3).
- 2026-12-01 — Q-1301: the ReproOS phone is built on plain AOSP by ReproOS itself, not the recommendation (sent to spec-writing-d3).
- 2026-12-01 — Q-1302: the phone aims for the broadest app compatibility; repackaged apps are preferred, any deterministically managed source is supported, nothing from Google is forced, and the user decides (sent to spec-writing-d3).
- 2026-12-01 — Q-1303: ReproOS hardened mode is built on KVM with a minimal Rust VMM (sent to spec-writing-d3).
- 2026-12-01 — Q-1304: a personal ReproOS server's cloud account can be Metacraft-held or user-held, behind one provisioning interface (sent to spec-writing-d3).
- 2026-12-01 — Q-1305: modified apps on a user's iPhone are signed with the user's own Apple identity (sent to spec-writing-d3).
- 2026-12-01 — Q-1306: Play binaries may be fetched with the user's own Google account only as a disclosed opt-in; the default stays non-Play sources (sent to spec-writing-d3).
- 2026-12-01 — Q-1307: the user-defined store may patch and re-sign a proprietary APK only for the user's own devices (sent to spec-writing-d3).
- 2026-12-01 — Q-1308: a public personal-cloud site may use a Metacraft-provided domain or the user's own; the user's own domain is preferred (sent to spec-writing-d3).
- 2026-12-01 — Q-1309: the decentralised group VPN technology is chosen by a research milestone started now (sent to spec-writing-d3).
- 2026-12-01 — Q-1095: separately built stackable-hooks shims chain their hooks on one function; removing a hook unlinks only its own step, in any order (operator's design).
- 2026-12-01 — Q-1096: concurrent first consumers of a leased state serialize materialization and refuse conflicts.
- 2026-12-01 — Q-1097: a run-edge's command is bound to `repro` and dies with it.
- 2026-12-01 — ReproOS goal (operator, extends Q-1307): "Please note that one of the goals of ReproOS would be to build open-source versions of app that are too difficult to patch due to thier licenses or other restrictions"; where a closed app cannot reasonably be patched, ReproOS builds an open-source alternative for its catalog (sent to spec-writing-d3).
- 2026-12-01 — Q-1309 input (operator): "I also have some existing research on VPNs and metadata-resistant messaging in the chat history of my chatgpt account which can probably be accessed"; the manager retrieves it for the VPN research milestone; private, never quoted in reproos.
- 2026-12-01 — Q-1099: a leased record is cleaned up by its own build's provider, and rooted.
- 2026-12-01 — Q-1100: the remote dev-session control API serves only TLS off loopback; plain HTTP on loopback only (certificate details proposed by the drafter).
- 2026-12-01 — Q-1101: the LqStress A/B is accepted as the fail-first evidence for the class-initialisation rule.
- 2026-12-01 — Q-1102: a Linux portable tarball is authenticated by a signed `SHA256SUMS`.
- 2026-12-01 — Q-1098: the certifying run refreshes the lock first; the existing before-and-after checks then cover the run.
- 2026-12-01 — Q-1103: `time-to-answer` accepts `auto`.
- 2026-12-01 — The operator approved reading their ChatGPT research on VPNs and metadata-resistant messaging read-only through a browser profile ("Read via a browser profile"); the manager retrieves it for VPN-12.
- 2026-12-01 — Q-1104: licence verification checks status and `accepted_until` only; `valid_from` is dropped from the keyring entry model because it adds no real option (operator: keep it only "If so").
- 2026-12-01 — Q-1105: host-service certificates from the development root are renewed by an agent-run renewal job.
- 2026-12-01 — Q-1106: the shipping Linux x64 launcher is built from the digest-pinned Debian image with a pinned apt snapshot.
- 2026-12-01 — Q-1107: x86_64-darwin is withdrawn; no Intel Mac build, and the Marketing promotion and download pages drop it (not the recommendation).
- 2026-12-01 — VPN-12 input: the manager retrieved one ChatGPT conversation, "E2E Messengers P2P VPNs" (gmail profile), to private storage; a title-based search may miss others, and the operator was told.
- 2026-12-02 — Q-1108: CI App tokens are scoped per job with `repositories:`, and secret-receiving actions are pinned by commit SHA.
- 2026-12-02 — Q-1109: the Windows ARM64 leg requires a native ARM64 Bash; emulated AMD64 Bash does not count (not the recommendation).
- 2026-12-02 — Q-1110: root workspace verification is optional; by default the user's URL over HTTPS or SSH is trusted, with `--trust` or a managed layer as the opt-in.
- 2026-12-02 — Q-1111: a freshly cloned `.envrc` is auto-trusted only for allow-listed URL prefixes.
- 2026-12-02 — Q-1112: the bootstrap trusted base is accounted for now.
- 2026-12-02 — Q-1114: when two voice triggers fire, the earliest verified onset wins.
- 2026-12-02 — Campaign commits carry only files under milestones/2026-11-25-Spec-Review-Campaign.data and the broker's brief; never repro.lock (coordinator). The stray repro.lock re-pin of d476d67261 is reverted.
- 2026-12-02 — Q-1116: a session that hangs before its first request is reported as `awaiting_first_request` by the proxy.
- 2026-12-02 — Q-1117: a prevented halt counts only when the stalled command or its exact re-run exits 0 (not the recommendation).
- 2026-12-02 — Q-1118: a branch stays active in the AREQ ledger until it has landed.
- 2026-12-02 — Q-1119: AREQ card numbers are allocated workspace-wide, and colliding cards are flagged.
- 2026-12-02 — Q-1113: a Jules `--parallel N` submission returns every session id.
- 2026-12-02 — Q-1115: after an idle checkpoint upgrade, the resume summary is sent at once when a schedule or watcher would not be re-armed; this amends OD-17's "never starts a turn".
- 2026-12-02 — Q-1120: a capped full listing resumes from its continuation to reach the tail.
- 2026-12-02 — Q-1121: the chat-history blob AAD moves to v2 and binds `session_kind`.
- 2026-12-02 — The campaign branch keeps its repro.lock (it pins the same reprobuild-packages commit as agents); the guard refuses any campaign commit that changes repro.lock, and the operator's sibling checkout is not moved again (coordinator, option 1).
- 2026-12-02 — Q-1122: `repro infra apply` refuses an undeclared host and always base-checks.
- 2026-12-02 — Q-1123: Nim Mode B runs a package's nimble build hooks through `nim e` as a monitored action with declared outputs (not the recommendation).
- 2026-12-02 — Q-1124: `.envrc` authorization binds every sourced input by default, as a configurable setting; the operator's referenced spec was not found, so the setting is drafted as a proposal.
- 2026-12-02 — Q-1125: checking runner availability before a run is the fleet tooling's job.
- 2026-12-03 — Q-1127: the compiler step clears the inherited `CPATH`; declared include directories are passed with `--passC:-I`.
- 2026-12-03 — Q-1128: the operator (Zahary Karadjov) approves `Trace-Writer-Shared-Library-Producer.md` and its amendment as implemented.
- 2026-12-03 — Q-1130: the 69 µs writer pause budget holds with a spare core.
- 2026-12-03 — Q-1131: conformance qualification (every MUST checked non-vacuously, plus a writer×reader matrix) is a release gate.
- 2026-12-03 — Q-1132: `meta.dat` totals stay reserved; readers derive the counts.
- 2026-12-03 — Q-1126: the Cargo target slot is not retired while any Cargo lock in it is held.
- 2026-12-03 — Q-1129: a trace with unknown event kinds is refused, never decoded partially; the product says it needs a newer CodeTracer, and the forward-compatibility claim is corrected.
- 2026-12-03 — Q-1124 (confirmed): no setting was implemented, so `[foreign_env] envrc_binding = "sourced" | "tracked"` (default "sourced") is the decision.
- 2026-12-03 — Q-1010: `safety-prompts` alone does not permit the Manager to `continue` a session.
- 2026-12-03 — Q-1011 (standing rule, the operator's): a "keep" answer for a Proposed commit is the operator's approval; the marker becomes "Approved — Zahary Karadjov, <date>" (2026-11-30 for Q-702's and Q-712's commits).
- 2026-12-03 — Q-1012: the example-recordings lane calls its workflow at `@dev` and reads codetracer's revision from a pin file (not the recommendation).
- 2026-12-03 — Q-1136: a partner link reaches the checkout as `mcl_ref` plus a 30-day last-click cookie, passed to billing as `metadata.partner_link`.
- 2026-12-03 — Q-1013: once a production release ships, every released build's local SQLite stores move only by forward migrations.
- 2026-12-03 — Q-1014: platform's issues move to their own pm repository, not agent-harbor-pm (not the recommendation).
- 2026-12-03 — Q-1015: the recorder issues no internal calls at hook depth after bootstrap, so the recorder-internal band goes; stub-page placement stays open.
<!-- cspell:ignore thier -->
- 2026-11-30 — Q-615: an io-mon-monitored process that dies by a signal grades the capture incomplete (event loss); accepted cost: lost cache hits for tools that kill their helpers, and battery D run A's expectation changes. (superseded 2026-12-03 by Q-1016)
- 2026-12-03 — Q-1016 (supersedes Q-615): the io-mon shim sets a per-thread in-flight word in shared memory around each hooked call; a death with the word set is event loss, and a death by signal alone is not.
- 2026-12-03 — Q-1134: a trace embeds each active filter file as `filters/<sha256>` (how filters apply to memory recorders is being researched).
- 2026-12-03 — Q-1135: `ct shell` uses instruction-0 injection to see every build child; uninjectable macOS binaries (hardened runtime without get-task-allow) are reported as uninstrumented.
- 2026-12-03 — Q-1018: reprobuild build-body bindings are exported with Nim's `*` marker (`let x* = ...`).
- 2026-12-03 — Q-1019: until A20 lands, high-stakes hosts are not admitted through the full engine's agent at stages 2–3; others may be.
- 2026-12-03 — Q-1020: a stale `RUNQUOTA_PARENT_LEASE` falls back to a host lease; a daemon below `SubLeaseMinor` is refused (exit 1, names the upgrade).
- 2026-12-03 — Q-1134 (follow-up): trace filters apply only to materialized traces (MCR/rr recordings are not filtered); Trace-Filters.md is renamed to say so and opens by explaining the scope.
- 2026-12-03 — Q-1017: spawn helpers and RunQuota's kqueue tree tracker move into one shared process library (RunQuota, ct test, reprobuild, io-mon); unmonitored macOS runs tear down by its member list.
- 2026-12-03 — Q-1151: H1 records a per-bucket out-of-turn split depth in the bucket block's reserved bytes, keeping the per-insert bound.
- 2026-12-03 — Q-1022: `repro anywhere --mode addon` asks on a real TTY when the plan id changes (unless disabled), otherwise hands over to `repro infra apply --plan <id>`.
- 2026-12-03 — Q-1341: a launch with its own LLM endpoint is captured and forwarded to that endpoint, not left uncaptured.
- 2026-12-03 — Q-1342: an organization may set a per-member cap; the lower of the member's and the user's own cap applies.
- 2026-12-03 — Q-1343: the captcha overcharge proposal (count, audit, suspend the provider until re-enabled) is approved by the operator.
- 2026-12-03 — Q-1344: compute idleness alone suspends a hosted CodeTracer session; an open tab does not hold compute (narrows Q-1203).
- 2026-12-03 — Q-1310: `--verify` reports replay fidelity: complete when the replayed exit equals the recorded exit.
- 2026-12-04 — Q-1021: a lost sequence floor is recovered from the evidence sink's record, else a producer-signed nonce-bound response; A19 builds both.
- 2026-12-04 — Q-1312: acceptance runs refuse an overridden `bb`; developer precedence is unchanged.
- 2026-12-04 — Q-1313: every number a caption displays must agree with the data; positioned subjects get an exact census.
- 2026-12-04 — Q-1314 (partial): divergence sampling takes final blocks only; whether anything is keyed on block height is being checked.
- 2026-12-04 — Q-1314: production samples are pinned by block hash (never height), only final blocks are sampled, and orphaned samples never count as divergent; the rate is divergent / (divergent + matched).
- 2026-12-04 — Q-1311: a per-object recording refuses processes with uninstrumented atomic sites at record time.
- 2026-12-04 — Q-1315: the GPUI capture lane waits a bounded time, then escalates and fails as `hung app`.
- 2026-12-04 — Q-1316: glibc 2.31 is the floor for Agent Harbor's portable tarball and, as a metacraft-dev-guidelines policy, for all distributed Linux software.
- 2026-12-04 — Q-1317: a new one-host failure counts against the change unless it also fails at the base revision on that host.
- 2026-12-04 — Q-1314a: a chain is marked debug-down when its divergence rate over 24 h exceeds a configurable threshold (default 10%); any non-zero rate is shown on its info page.
- 2026-12-04 — Q-1318: the shared-memory consumer parks with a mandatory bound and never busy-polls.
- 2026-12-04 — Q-1319: nim-shm-queue reservations carry their owner, and a ticket unpublished past a short deadline is skipped and counted (dead or wedged writer).
- 2026-12-04 — Q-1320: a workspace page's crumb shows that page's workspace.
- 2026-12-04 — Q-1321: the inbox explanation strip stays in the status bar, as built.
- 2026-12-04 — Q-1323: operator supply counts the load the eligible people can serve.
- 2026-12-04 — Q-1324: VCS metrics read only the commit's `.gitattributes` (global and system attributes ignored).
- 2026-12-04 — Q-1325: Agent Harbor publishes prices in every currency; a bundle's floor is the published price in its currency (no exchange-rate rule).
- 2026-12-04 — Q-1326: the Partner liability cap counts every commission earned, however settled.
- 2026-12-04 — Q-1327: commission on a prepaid annual sale is earned a twelfth per month of service.
- 2026-12-04 — Q-1328: at a Partner's exit customers migrate only by their own choice, via a per-customer token.
- 2026-12-04 — Q-1322: away-work remedies are verified only by a real fall in the share; other clears are `inconclusive`.
- 2026-12-04 — Q-1329: the first error of a new aggregation key in an hour is reported at once (after a short random delay).
- 2026-12-04 — Q-1331: D6 (source posture) stays open; the source-posture pages stay held and `5f0cebc`'s Partner Program text is reverted.
- 2026-12-04 — Q-1332: the $15 Enterprise tier is bought self-serve; "Talk to us" stays for the custom tier.
- 2026-12-04 — Q-1333: a stale explicit `X-AH-Team` is refused with 403; only the stored hint falls back.
- 2026-12-04 — Q-1334: vault audit rows are written through an outbox in the request's own transaction (supersedes the 2026-09-24 ordering for this rule).
- 2026-12-04 — Q-1330: password sign-in is limited per account and source IP, with a higher per-IP ceiling.
- 2026-12-04 — Q-1336: background-grant consent rejects obvious errors; every background start re-checks and alerts the grant's owner on failure.
- 2026-12-04 — Q-1338: a static design review does not end refinement; only a rendered review can.
- 2026-12-04 — Q-1335: owner quorums scale with the number of owners; a sole owner acts alone with step-up 2FA and a hardware-key break-glass credential.
- 2026-12-04 — Q-1339: the executor gateway and badge service roles get EXECUTE on the tenant read accessors only.
- 2026-12-04 — Q-1340: hosted PostgreSQL gets a pg_dump corpus and a three-release rollback test (reverses the 2026-10-25 exclusion).
- 2026-12-04 — Q-1000: commit 84f7cf69 is kept, approved by the operator.
- 2026-12-04 — Q-1337: the session's AHR is the notification queue's durable log; the SQLite queue is rebuilt from it.
- 2026-12-04 — Q-1001: commit 528058d0 is kept, approved by the operator.
- 2026-12-04 — Q-1008: imported passkeys sign under a hub signing lease (one holder, fencing number), so counters never regress.
- 2026-12-04 — Q-1023: secrets are never passed on argv in any profile; typed delivery only.
- 2026-12-04 — Q-1024: provisioned secrets use authenticated HPKE with the sender key pinned in the measured configuration.
- 2026-12-04 — Q-1026: the canonical trace classifier takes a scope descriptor (file, package, code object).
- 2026-12-04 — Q-1027: calls and returns across a skipped scope attach to the nearest traced ancestor.
- 2026-12-04 — Q-1028: the JS recorder records a return only on completion after `finally`; unwinding stays Phase 2+.
- 2026-12-04 — Q-1025: trace filter value policies compose by appending; relaxing an earlier redaction must be explicit.
- 2026-12-04 — Q-1031: at a usage-window reset, carried spend is charged to the next window.
- 2026-12-04 — Q-1032: credential policy classes are planned jointly over shared accounts.
- 2026-12-04 — Q-1033: `os=` and `role:` recipient selectors resolve within the sender's workspace or campaign.
- 2026-12-04 — Q-1029: every shell-recorder event line carries its producer id and a sequence number, mapped to a CTFS thread.
- 2026-12-04 — Q-1030: a shell recording ends at the root script's exit; late events get a bounded drain, then are dropped and counted.
- 2026-12-04 — Q-1034: a lost Homeostate dispatch response is reconciled by re-sending under the same Idempotency-Key before `response_lost`.
- 2026-12-04 — Q-1035: a bare `Acknowledge` never satisfies `expect_response=true`.
- 2026-12-04 — Q-1036: PgBouncer authenticates socket clients by peer and TCP clients by SCRAM via `auth_query`.
- 2026-12-04 — Q-1037: an Aztec ChainSnapshot carries queued transactions, unsealed L1-to-L2 messages and registered contracts.
- 2026-12-07 — Q-1040: rejected as a reviewer error; every IOCTL replays from the recording (pure-consume, hard-fail on a consume failure), so no per-code replay policy is needed.
- 2026-12-07 — Q-1038: the standalone load balancer's multi-host backend transport is specified first, then enforced by the module.
- 2026-12-07 — Q-1039: `bootevt.bin` gets a version bump, keeps bit flags with exactly one class bit per slot, and binds its sidecar to the run.
- 2026-12-07 — Q-1041: reprobuild's binary cache spec gains a multi-tenant authorization section (branch-scoped write namespaces), modelled on existing Nix caches.
- 2026-12-07 — Q-1043: early CPU-identity reader threads are matched on replay by recorded creation provenance, with no refusal.
- 2026-12-07 — Q-1044: a turn owner's creator chain is released by running the nearest runnable ancestor.
- 2026-12-07 — Q-1045: writes in flight at process exit are published at the exit barrier.
- 2026-12-17 — Q-1046: reprobuild's hook reconciler journals a transition before its first write and owns the resumable/refuse state set (Cardano and Fuel installers rely on it).
- 2026-12-17 — Q-1047: the Fuel variable-identity map v1 binds the SHA-256 of each source it names.
- 2026-12-17 — Q-1048: `ct-print --json` marks undecodable values with a `valuesError` field; the stderr warning stays.
- 2026-12-17 — Q-1049: logical-context switches get their own record; `ThreadSwitch` carries only OS thread ids.
