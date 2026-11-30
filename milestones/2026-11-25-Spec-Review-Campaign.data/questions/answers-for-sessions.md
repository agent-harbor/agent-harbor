<!-- cspell:ignore runquota CTFS dinit ctfs Ungate ungate reactivations gset GDAP ENISA's ENISA enisa EDPB Bitwarden Bitwarden's Zitadel's unreplayable uncacheable snda signups runquota's RQSP replayability rebalances querypressure PARTUUID onprem memwrites liburing Kleppmann empting dpas clawback authorises anonymization agetty infromation cometitive -->

# Answers for sessions

Entries a confirmation session can act on, written by the question broker. The manager launches follow-up sessions from this file.

## Handed over (for the manager to relay to the owning campaign; not asked)

- Q-214 (agent-harbor, issues/2026-11-29-an-imported-session-is-given-no-team-so-it-becomes-organization-level-and-visible-to-every-team.org): Which visibility does an imported native session get (owner-private, the executor's shared team, or organization-level)?
- Q-215 (agent-harbor, issues/2026-11-29-the-visible-site-admission-margin-covers-one-candidate-per-other-site-while-a-burst-at-each-site-on-one-reading-admits-a-full-budget-at-each.org): What does the visible-site admission margin guarantee before a site's admissions reach the other sites?
- Q-216 (agent-harbor, issues/2026-11-14-a-task-launched-with-a-parent-session-skips-its-contracts-workspace-preparation.org): Is a task admitted with its own contract and a `parent_session_id` (event fan-out) prepared from its contract?
- Q-217 (agent-harbor, issues/2026-11-29-a-sessions-events-conversation-and-recording-routes-serve-its-transcript-on-the-unauthenticated-tenant-zero-path-while-sds5-says-http-callers-are-closed-out.org): In what order do the session routes' consumers (terminal view, `ah agent replay`, WebUI) get data credentials?
- Q-218 (agent-harbor, specs/Voice-Apps.md D4 (voice-apps question 3)): Desktop Manager wake: may ambient input reach a session waiting in the focused window while D4 is pending?
- Q-317 (agent-harbor + platform, agent-harbor milestones/Hosted-Tenant-Isolation.milestones.org M10 (ahp-b1 ADM-4; r2bap-b1 #3)): Who may release a blocked organization deletion, and on what evidence?
- Q-490 (metacraft-specs (back office), mc-b1 F8): per-record key family vs dependency check
- Q-512 (reprobuild-specs, issues record 5f7fcac4 (SUP-4)): Which deliverable owns SUP-4
- Q-513 (codetracer-specs, r6ct F4; CTFS-Binary-Format.md §2.16 M-1): Multi-writer comparison design

See each Q file for the owner and the evidence.

## Answered by the specs (not asked; act on the quoted text in each Q file)

- Q-008 (all trackers, Issue-Hunting-Campaigns.md:328; Provisional-Issues.md:323,383): Do awaiting-decision records count toward the 10? (no; own bound, default 5) **Reopened 2026-11-30 by Q-001 (per-bundle bound): do not act on it.**
- Q-009 (all trackers, Provisional-Issues.md:311-328; Issue-Hunting-Campaigns.md:317): Does a gap shown by search count as confirmed? (only with a committed lint)
- Q-010 (campaign, Provisional-Issues.md:383; Issue-Hunting-Campaigns.md:334,422): Run round 12 / hold back clusters? (no new review while at the questions bound) **Reopened 2026-11-30 by Q-001 (per-bundle bound): do not act on it.**
- Q-011 (ah, codetracer-pm, reprobuild-pm, Issue-Files.md:454; Provisional-Issues.md:418-435): Status words when lint or a tracker disagrees (spec vocabulary; local guide wins)
- Q-012 (all trackers, Provisional-Issues.md:338,348,169): Close a document-only record in its spec commit? (yes)
- Q-102 (agent-harbor, issues/2026-11-29-session-lifecycle-calls-an-ended-session-dormant-...org): Does delivery resume a completed, failed or cancelled session?
- Q-211 (agent-harbor, issues/2026-11-29-milestone-complete-run-tests-runs-no-test-so-closure-trusts-whatever-verification-status-the-file-records.org): Implement `--run-tests` or remove it?
- Q-212 (agent-harbor, (ledger item) specs/Manager-Agent.md § Across a restart): Does the owner accept that a crash consumes the scheduled evaluation point being evaluated?
- Q-213 (agent-harbor, (ledger item, waiting) specs/Hosted-Tenant-Isolation.md § Hosted session placement): Does a hosted REST executor ever serve root sessions of more than one organization?
- Q-315 (agent-harbor + platform, platform specs/Platform-Architecture-Map.md § 5; agent-harbor specs/Glossary.md (ahp-b4 F06)): Which document names the canonical org id: the Glossary or the platform map?
- Q-316 (platform, issues/2026-11-29-pagers-b-and-c-sell-only-bring-your-own-subscriptions-while-every-paid-page-must-also-offer-inference-from-agent-harbor.md): Must the paid pagers offer inference bought from Agent Harbor as well as BYOS?
- Q-420 (io-mon, reprobuild-specs issues/2026-11-29-io-mon-says-no-interest-set-can-move-the-grade-while-it-gates-the-process-records-the-grade-is-derived-from.md): Ungate the process lifecycle kinds, or withdraw §6's invariance claim?
- Q-421 (metacraft-dev-guidelines, issues/2026-11-28-the-external-red-promotion-exception-contradicts-the-rule-that-required-checks-pass-before-dev.md): Does the 2026-11-11 external-red promotion exception govern, or the policy's required-checks rule?
- Q-422 (metacraft-dev-guidelines, issues/2026-11-28-pm-17-permits-a-public-link-to-a-private-document-that-public-docs-referencing-specs-prohibits.md): May public content link to a private document (PM-17), or never (public-docs-referencing-specs)?
- Q-514 (reprobuild-specs, Profile-Compilation-Model.md § Sandboxing): Hosted multi-tenant profile service as a direction

## Operator decisions

### Q-001 — the bound of ten is counted per bundle (2026-11-30)

- Decision: the unconfirmed-provisional bound is tracked per reviewed bundle (cluster). Its job is to stop a further
  review of that bundle while the findings of its earlier review are still being addressed; it does not cap filing
  per tracker or per campaign.
- Applies to: agent-harbor `specs/Fleet-Balance/Issue-Hunting-Campaigns.md` (lines 323-336, the bound and the
  `spec-review` iteration rule), `ah-lib/guides/Provisional-Issues.md` (lines 374-383), D5, and the campaign's
  filing brief `experiment/filing-briefs/confirm-batch.md` (Stage on the bound). Supersedes the answered-by-spec
  readings in Q-008 and Q-010, which rested on the per-tracker count: re-evaluate both.
- Drafted wording (replaces the first sentence at `Issue-Hunting-Campaigns.md:323`; mirror it in
  `Provisional-Issues.md` § the bound):

  > The bound counts per reviewed bundle. While the provisional issues filed from one bundle's review that still
  > wait for a test number `fleet.balance.hunt.max-unconfirmed` (default 10), no further review of that bundle
  > starts, so a bundle is not re-reviewed while its earlier findings are being addressed. The bound does not
  > limit how many findings are filed or confirmed.

### Q-002 — "Proposed" spec commits go to the operator one by one (2026-11-30)

- Decision: none of the ~17 design-level `Proposed` commits stands as reported. The broker puts each to the
  operator, prepared through the evaluation process, as a short situation with the personas or components involved.
  No confirmation session acts on these commits until its question is answered.
- Also decided: the "describe a situation or story" technique for presenting questions is filed as manager
  guidance in `~/dotfiles/docs/old-school-tmux-home-fleet-development.md` and in agent-harbor ah-lib. The broker
  does this.

### Q-003 — a spec keeps a status marker and a link only (2026-11-30)

- Decision: a marker other than ✓ links to the issue or milestone that records what is missing; narrative about
  today's behaviour moves into that record. Owners sweep at their next edit of a file; the two reprobuild known-gap
  gates (and the ReproOS KG-11 register, `9bbae6a5`) are retargeted to linked records.
- Applies to: `ah-lib/guides/Spec-Driven-Development.md` (after the marker table, line 82),
  metacraft-dev-guidelines `documentation-conventions.md` § "Implementation Status" (line 63), and the
  current-state findings in the 11 reports listed in `Q-003.md`.
- Drafted wording (unchanged from `Q-003.md`):

  > A marker other than ✓ links to the issue or milestone that records what is missing. The spec does not describe
  > today's behaviour where it differs from the design: that description belongs in the linked record.

### Q-511 — single-record owner decisions are asked one by one (2026-11-30)

- Decision: no bulk approval. Each item in `Q-597.md`, `Q-598.md` and `Q-599.md` (about 55) becomes its own question
  to the operator, in batches of at most four. No session applies a `Proposed:` choice from those records before its
  question is answered.

### Q-501 — running leases live in a versioned shared-memory file (2026-11-30)

- Decision (the operator's own design): RunQuota persists running leases in a shared-memory file with a lifetime
  independent of the daemon; its record layout is a versioned contract kept across upgrades, like a file format.
- Applies to: reprobuild-specs `Build-Engine-And-Scheduler` § "Failure Semantics" (the MAY/SHOULD sentence), the
  RunQuota transport/layout specs (`RunQuota-Repository-Layout.md`), and the ~10 restart/over-admission records
  listed in `Q-501.md`. The session must still specify: behaviour after a host reboot (the file is gone, and so are
  the leases), the rule for an unknown or newer format version, and which shared-memory library carries the file.
- Drafted wording (replaces the recommended option's draft in `Q-501.md`):

  > The daemon records every running lease (its session, resource vector, pid and process start stamp) in a
  > shared-memory lease file before it answers `LeaseRunning`. The file outlives the daemon process: a daemon that
  > restarts or is upgraded maps it, charges the recorded leases against the budget as supervisor-lost leases, and
  > releases each one whose process is gone under the supervisor-lost orphan policy. The file's record layout is a
  > versioned contract kept across upgrades like an on-disk format: every record carries a format version tag, and
  > a daemon that finds a version it cannot read grants nothing until an administrator resolves it. A lease
  > reference carries the daemon-run identifier it was granted under; a reference from another run is refused.

### Q-503 — hostile same-user code: a limit in `trusted`, closed in `hardened` (2026-11-30)

- Decision: one rule for the ~10 records listed in `Q-503.md`; `hardened` controls become milestone M8 items.
- Applies to: reprobuild-specs `Distributed-Execution-Threat-Model.md` § 3a and the threat models of the elevation,
  add-on and gate specs named in `Q-503.md`.
- Drafted wording: as in `Q-503.md`, with one change required by Q-003 (a spec keeps no current-state register):
  write the `trusted` acceptance as the profile's design statement, not as a "Known gaps" entry; each `hardened`
  control that is not built yet gets a status marker linking its M8 item.

### Q-502 — a widened RunQuota query returns aggregates only (2026-11-30)

- Decision: non-administrator participants get per-key aggregates; other uids' rows, extension rows and exports go
  only to their owner or an administrator.
- Applies to: the RunQuota observation-query spec (one owning section; the other three point to it, see
  `Q-502.md`), runquota's host-scope query and its test `t_observation_query_interface.nim`, QueryPressure,
  QuerySizing bit 1 and merges.
- Drafted wording: unchanged from `Q-502.md`.

### Q-004 — agent-harbor issue records move to agent-harbor-pm (2026-11-30)

- Decision: agent-harbor's issues move to `agent-harbor-pm/issues/`; no deviation entry. Not the recommendation.
- Applies to: agent-harbor-pm `README.md` (PM-14 and the deviation register entry that calls this unsettled),
  agent-harbor `ah-lib/specs/Issue-Files.md` and the `ah agent issue` tooling, about 1,300 records, and every record
  this campaign filed in agent-harbor's `issues/`. Needs a milestones file of its own (the move, the tooling, the
  links that point at in-repo records). Whether platform's in-repo `issues/` moves too was not asked: put it to the
  operator before the plan covers platform.
- Drafted wording (PM-14, replacing the "not a settled deviation" note):

  > agent-harbor files its issues in `agent-harbor-pm/issues/`, like every other family. `ah agent issue` and the
  > issue-file format (`ah-lib/specs/Issue-Files.md`) target that repository.

### Q-702 — keep the tenant-move deletion commits (2026-11-30)

- Decision: agent-harbor `dfb3bd39fc` and `5912521ce` stand as written (delete item by item, keep anything changed
  since the export, re-verify the target first). Their two records proceed to the gap plan for TDM-AREQ4
  (`specs/Tenant-Data-Moves.md:459`). No spec edit needed.

### Q-712 — keep the CTFS follow-reader commits (2026-11-30)

- Decision: codetracer-specs `f943fed8` and `09befce6` stand (finished means the container says so; follow mode uses
  the container reader protocol). The reader code work goes under CKF-6a; the two records proceed. No spec edit
  needed.

### Q-013 — ~/ah/dev records the default project set (2026-11-30)

- Decision: `repro ws enable --default` in `~/ah/dev`, run by the broker, so pushes from this workspace pass the
  pre-push gate. Nothing for a session to do.

### Q-014 — the campaign record lands on agent-harbor `agents` (D1 settled, 2026-11-30)

- Decision: the campaign branch `campaign/spec-review-fleet` lands on `agents`. `milestones/*.data` is not part of
  `agent-harbor-public` (`scripts/sync-to-public-repo.sh` publishes only `ah-lib/`, the docs app, the REST client
  and the OpenAPI dump). The broker lands it through the queue as a merge of the campaign branch into
  `origin/agents`, built without touching the manager's checkout, on the registered branch
  `campaign/spec-review-fleet-land`. Later campaign commits land the same way.

### Q-101 — schema flattens are a development-only practice (2026-11-30)

- Decision (the operator's words): "schema flattens are acceptable only during development. Once we reach production,
  the practice should be outlawed."
- Applies to: agent-harbor `specs/Database-Promotion-Gates.md` (line 535, the flatten), `specs/Local-State-Recovery.md`
  (lines 152-160), the DBISO milestones (M8, M10), `ah-migrate`, and the five reports listed in `Q-101.md`.
- Drafted wording (for the flatten rule in `Database-Promotion-Gates.md`):

  > A flatten is allowed only for a database of a development deployment. A production database is never flattened:
  > `ah-migrate` refuses it, with no override, and the database moves only by forward migrations.

  The session defines what marks a deployment as production (its environment, not whether it holds rows) and gives
  DBISO-M10 a PostgreSQL forward-migration path.

### Q-301 and Q-705 — a failed billing close holds the purge (2026-11-30)

- Decision: organization deletion waits at `billing_closed`; `org_deletion.rs` cancels at Stripe through ah-billing;
  a stuck provider raises an alarm. Platform commit `c9ec5c2` (erasure drives the same saga) stands.
- Applies to: platform `specs/Platform-Commercial.md` § 6 (line 2899, the sentence allowing the purge is removed),
  `specs/Operator-Console-PRD.md:615` (Flow L, already changed by `c9ec5c2`), `org_deletion.rs`, and the records in
  `Q-301.md` and `Q-705.md`. The code is live: the gap record needs a strict expected-failure test.

### Q-619 — macOS teardown kills by io-mon identity ledger (2026-11-30)

- Decision: On macOS, lease teardown kills every process identity (pid and start time) recorded by io-mon's process-tree ledger and census, whatever its process group or session, and the teardown proof checks that no recorded identity remains. Group signalling alone no longer counts as proof on macOS.
- Applies to (from `Q-619.md`):

  Q-598 rows 17 and 25 (rbx-b1; rb-b7 dm4); record "provisional — blocked on an owner decision"; also settles the Distributed-Execution lease claim.

  > "Group and session signalling cannot meet requirement 2 on macOS: After a fork, any process can call `setsid()` ... macOS has no cgroup, no Job Object and no subreaper"

- Drafted wording for the recommended option:

  > On macOS, teardown kills by identity: every descendant identity (pid and start time) recorded by io-mon's tree ledger and census is stopped and then killed, whatever its process group or session, and the proof is that no recorded identity remains live.

### Q-629 — reprobuild DSL exports are opt-in (2026-11-30)

- Decision: reprobuild build-body bindings are private by default; only bindings marked for export are reachable and enter the interface artifact, and consumers resolve against the generated interface stub, so a private rename no longer rebuilds consumers.
- Applies to (from `Q-629.md`):

  Q-598 rows 22 and 27 (rb-b5 P1; r2rb-b1 F10 "shape of build exports"); record "provisional — governing statement recorded 2026-11-18; needs an owner decision on the shape of the fix".

  > "Validation-Criteria.md §"Package And Interface Artifacts" governs ... What is still undecided is the shape of the fix ... 1. Opt-in export (the proposal above)."

- Drafted wording for the recommended option:

  > A build-body binding is private unless marked for export. Only exported bindings are reachable as `<project>.build.x`, and only their names and typed output records enter the interface artifact; consumers resolve against the generated interface stub.

### Q-635 — ReproOS generation update is a full transaction (2026-11-30)

- Decision: A ReproOS generation update is one transaction: prepared → pending-boot → confirmed, a bounded number of boot attempts before falling back to the last confirmed generation, B sealed alongside A before the switch, and one-way migrations setting a rollback floor.
- Applies to (from `Q-635.md`):

  Q-598 rows 26 and 39 (rb-b8 F8 "pre-seal B alongside A, retire A later"; ros-b1 F2/F3 "the transaction design").

  > "A generation is `prepared` ... `pending-boot` ... then `confirmed` after a successful boot ... A one-way migration run by a generation marks it as the rollback floor ... while A is running, add a seal for B's predicted values ... alongside A's"

- Drafted wording for the recommended option:

  > A generation update is a transaction: B is prepared and read back, sealed alongside A for B's predicted PCR values, published as pending-boot and confirmed after a healthy boot. A candidate boots a bounded number of times before the last confirmed generation is selected again. A one-way migration marks its generation as the rollback floor; rollback below it needs a snapshot taken before the migration.

### Q-615 — a monitored process killed by a signal is event loss (2026-11-30)

- Decision: not the recommendation. Any monitored process that dies by a signal grades the capture incomplete; this
  closes the window between the real call returning and the record reaching shared memory, at no hot-path cost.
- Accepted costs: builds whose tools kill their own helpers (timeouts, failing `make -j`) lose cache hits; io-mon's
  real-build oracle (battery D run A) turns red, so its expectation is changed in the same work.
- Applies to: io-mon `spec/io-mon-Lossless-Event-Capture.md` § the residual (lines 91-111), the reprobuild LF-7
  record (Q-598 row 16; r2rbx-b1 F09, r4rbx F2, r2io-b1), and io-mon's strict expected-failure test `e727c97`
  (`tests/linux/test_io_mon_kill_after_mutation_before_publish.nim`), which becomes the fix's test: it flips when
  the fix lands.
- Drafted wording (replaces the residual paragraph, "The residual is a producer killed after the real call returns
  ... The detection mechanism is not yet chosen"):

  > A monitored process that terminates by a signal is event loss: the final merge grades the capture incomplete,
  > whatever was published. A producer can be killed after its real call returns and before its record is
  > published, and no record marks that instant, so death by signal is the only observation that covers it. A build
  > whose tool kills its own helpers therefore loses cache hits for that action; this is the accepted cost.

### Q-616 — port the shared-memory capture to macOS and Windows next (2026-11-30)

- Decision (the operator's words): "We need to build the same shared memory model on Windows and macOS ASAP".
  Lossless Event Capture M4 (macOS) and M5 (Windows) move from `todo -- DEFERRED` to the next priority, porting
  Linux's publish-before-return model. No interim grading change was chosen.
- Applies to: io-mon `milestones/io-mon-Lossless-Event-Capture.milestones.org` (M4 and M5 status lines, 999 and 1018;
  the plan's "REMAINING" line), `src/io_mon/writer.nim:20` (`hostUsesFileFallback`), and the kill-before-flush record
  (Q-598 row 19; rb-b1 #6, r4rb5 F01, r10rb F01). The record stays open, linked to M4/M5: Failure-Semantics.md's
  "Ambiguous correctness failures MUST fail closed" stays violated on macOS and Windows until they land.
- No spec wording: a plan priority change. Suggested status line for M4 and M5: `:status: todo -- NEXT (operator,
2026-11-30: same shared-memory model on macOS and Windows as soon as possible)`.

### Q-638 — close D8 with a privilege split and a ramfs sink (2026-11-30)

- Decision: not the recommendation. The full engine's agent stays an add-on-host entry point, and D8 is closed by
  code: a privilege split so no decoder of untrusted profiles runs as root, and a ramfs sink so secrets never touch
  the SD card or any persistent disk.
- Applies to: reprobuild-specs § 15 and TM-6 (the D8 entries), the D8 records (Q-598 rows 28 and 36; r4rb1 F1/F8,
  x3rb f6), and a new milestone in the owning plan whose exit condition is D8's second one.
- Drafted wording (replaces the recommended option's acceptance):

  > The full engine's agent is a permitted add-on-host entry point. It never writes a secret to persistent storage:
  > `--secrets-dir` is a ramfs sink. Profiles are decoded by an unprivileged process; only the narrow privileged
  > half that applies a decoded, validated result runs as root.

### Q-670 — every supervising client sub-leases under an inherited parent (2026-11-30)

- Decision: the engine, `runquota run` and `runquota acquire` take a sub-lease under `RUNQUOTA_PARENT_LEASE`.
- Applies to: the RunQuota protocol spec's sub-lease section and the record (Q-599 row 14; r10rbq, r11rbq F10,
  part 1 of 3).
- Drafted wording (unchanged from `Q-670.md`):

  > A supervising client started with `RUNQUOTA_PARENT_LEASE` (the engine, `runquota run`, `runquota acquire`)
  > requests a `SubLease` from that parent, never a host lease. The sub-lease reserves no memory beyond the
  > parent's, its minimum width is clamped to the parent's width, and `denied` fails the client at once.

### Q-618 — reprobuild stamps each action's start and checks inputs against it (2026-11-30)

- Decision: the ninja 1.12-style start-stamp check, behind the knob `input-stability = off | check | strict`
  (default `check`); a record made under `off` is never published. Prior art and costs: `Q-618.md` § research.
- Applies to: reprobuild-specs Incremental-Invalidation Step 5 item 5 and § 3.3a (the accepted residual goes), the
  three records listed in `Q-618.md`, and the engine's record insertion.
- Drafted wording (Incremental-Invalidation Step 5, item 5; unchanged from `Q-618.md` option 1):

  > Before inserting the record, the engine compares the change version of each input the record lists with the
  > filesystem stamp taken when the action started (a sentinel in the build directory, stat-ed at start). An input
  > that is not older than the stamp, and is not the recorded output of an upstream action of this build, means the
  > record may not describe what the action read: the outputs serve this build, and no record is inserted. The knob
  > `input-stability` selects `check` (this rule, the default), `strict` (the Nim provider's rule for every action)
  > or `off` (no check). A record made under `off` is never published.

### Q-631 — staged data stores are a ReproOS substrate (2026-11-30)

- Decision: a ReproOS specification owns the store-provider contract and the multi-store cut; Remix cites it; system
  and home generations reuse it, together with Q-635's generation-switch transaction. A ReproOS milestone follows.
- Applies to: Remix-Protocol.md OD-12 and § "Activation and migrations", the new ReproOS substrate spec, the M6
  blocker record and the ros-b1 rollback record (`Q-631.md`).
- Drafted wording (unchanged from `Q-631.md`):

  > Staged data stores are a ReproOS substrate: a ReproOS specification defines the store-provider contract and the
  > multi-store cut that commits with the generation pointer, and Remix-Protocol.md cites it.

### Q-608 — CodeTracer pipe reads: finding rejected (2026-11-30)

- Decision (operator: "No real pipes are used during replay. The recording carries all the infromation that was read
  from the pipe during recording, so the replay order of execution is not relevant here"): reads stay unordered.
- The spec already agrees (`MCR-Emulator-Replay-Contract.md:58-76`, `:2442`, codetracer-specs `latest` 7befb01c), so
  no spec change. The record (r10ct #4, Q-597 row 21) closes as a reviewer error; the earlier "owner decision"
  pointer in that record is answered by this ruling.

### Q-105 — scheduled tasks get their own grants (2026-11-30)

- Decision: not the recommendation. Two new org-context request categories gate scheduled-task operations; team
  membership is still required for a team's schedules.
- Applies to: agent-harbor `specs/Organizational-Context.md` § Request categories (line 184),
  `specs/Scheduled-Tasks.md:521-522`, the scheduled-task route handlers and the Manager-Agent tools, the record named
  in `Q-105.md` and its integration test.
- Drafted wording, a new row pair in `Organizational-Context.md` § Request categories:

  > | `scheduled_task.read` | List the workspace's schedules, read a schedule and its runs |
  > | `scheduled_task.admin` | Create, change, pause, resume, trigger, cancel and delete a schedule |

  and replacing `Scheduled-Tasks.md:521-522`:

  > Authorization uses the org-context request categories `scheduled_task.read` (list, get, runs) and
  > `scheduled_task.admin` (every change) ([Organizational-Context.md § Request categories](Organizational-Context.md#request-categories)),
  > in addition to membership of the schedule's team
  > ([Organizations-and-Teams.md § Membership and Access](Organizations-and-Teams.md#membership-and-access)). A
  > refused call on another team's schedule answers `404`, as an unknown id does. The Manager-Agent tools apply the
  > same check for the principal the Manager acts for.

  Gap record: the existing record; its test becomes: a principal without `scheduled_task.admin` (or not in the team)
  is refused and the schedule is unchanged; control: a team member holding the grant succeeds.
