<!-- cspell:ignore SAVEPOINT deepreview blocktracer maxage IIRC cachable implemened Decentralised ROSHM ROSMCAT ROSMOB chaind decentralised shuold thier superadmin superadmin's CPATH CPLUS Solana configurably getentropy getrlimit neccessary recrator BASHPID Homeostate bootevt Cardano recognising -->

<!-- cspell:words omnibox -->

<!-- cspell:ignore desribed -->

<!-- cspell:words capchas granual -->

<!-- cspell:ignore runquota CTFS dinit ctfs Ungate ungate reactivations gset GDAP ENISA's ENISA enisa EDPB Bitwarden Bitwarden's Zitadel's unreplayable uncacheable snda signups runquota's RQSP replayability rebalances querypressure PARTUUID onprem memwrites liburing Kleppmann empting dpas clawback authorises anonymization agetty infromation cometitive sigaltstack debugserver sigprocmask sigreturn sigsuspend filemap undiscounted BEAMREC JSREC PHPREC PYREC RBREC geid redispatching Permille Recint splitmix -->

# Answers for sessions

Entries a confirmation session can act on, written by the question broker. The manager launches follow-up sessions from this file.

## Standing rules (apply to every follow-up session)

- **The live codetracer.com site outranks the marketing and website specs** (operator, 2026-12-01, Q-1058:
  "Add offering, but you have to be careful with these specs because the codetracer.com web-site is already implemented and the online version was vetted more than the specs that you are reviewing and fixing now. This should be recorded somewhere. I don't want to reset the specs to match what have been implemented, because it's still a work in progress. I guess we'll end up taking the best of all worlds (but still more likely to be closer to the web-site as it's implemented right now on codetracer.com)"). The live site is more vetted than codetracer-pm's marketing and website specs (`Marketing/Offering-Map.md`,
  `Website-IA.md`, `Marketing/Home-Copy.md`, `Rollout-Roadmap.md`, the pricing specs). A session that edits those
  specs compares the text with the live site and leans toward the site; it does not reset the specs to the
  implementation, which is still a work in progress. Every difference it finds is recorded (in the spec's open
  questions or an issue), not silently resolved in either direction.

- **The operator's "keep" approves a Proposed commit** (operator, 2026-12-03, Q-1011). When the operator answers
  "keep" for an agent-written Proposed commit, that is their approval: the follow-up replaces the "Proposed" marker
  with "Approved — Zahary Karadjov, <date of the keep answer>".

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

- **Extended by Q-1340 (2026-12-04):** hosted PostgreSQL also gets a `pg_dump` corpus and a rollback test against the
  newest three releases, reversing the 2026-10-25 exclusion of hosted PostgreSQL from fixtures and rollback tests.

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

**Superseded 2026-12-03 by Q-1016** (the in-flight word); do not apply this entry.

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

### Q-010 — dropped after re-evaluation (2026-11-30)

- Settled by Q-001: a bundle at its per-bundle bound is not re-reviewed; round 12 already ran (6 clusters, 2026-11-30
  07:08–09:07, `~/spec-review-run-r12`). Later rounds follow the per-bundle bound. Q-008 (do records awaiting a decision
  count toward that bound) stays open.

### Q-858 — CodeTracer local debug endpoints authenticate their client (2026-11-30)

- Decision: the DAP endpoint carries a random per-run token checked before `attach`/`launch`; the debugserver RSP listens on a 0600 Unix socket (a token where TCP is needed).
- Applies to: codetracer-specs Editor-Hosted-Front-Ends.md (pane-server protocol version 1, the DAP bullet) and debugserver.md; nvim-dap and dap-mode plugin changes; inbox d006 Q1 and d019 Q14; related Q-507.
- Drafted wording (unchanged from `Q-858.md`):

  > `dap: {host, port, token} | null` ... **The DAP endpoint** listens on loopback at the
  > port `initialize` names and serves only a client that has proved it holds the token:
  > every request before an `attach` or `launch` whose arguments carry `token` equal to
  > `initialize`'s is answered with an error and the connection is closed. The token is
  > random per pane-server run, is sent only over the editor's stdio pipe, and is never
  > written to a file or a command line.

### Q-861 — refused boundary requests expire with the site key's retention (2026-11-30)

- Decision: a refused request's row is deleted once older than its site key's `retention_days`, by the ingest maintenance pass; this also answers the codetracer-pm record of 2026-10-27 (refused boundary sessions) with its option A.
- Applies to: codetracer-specs Boundary-Ingest.md § 8; the 2026-10-27 codetracer-pm record; inbox d006 Q4.
- Drafted wording (unchanged from `Q-861.md`):

  > A refused request's `boundary_batch_refusals` row is deleted once its `received_at` is
  > older than its site key's `retention_days`, by the ingest's maintenance pass.

### Q-905 — io-mon runs context-sensitive trapped calls through a resume stub (2026-11-30)

- Decision: signal-mask, sigaltstack, self-signal and interruptible blocking calls are issued from a resume stub in the program's own context; other calls stay one-trap; a differential test per listed call against an unmonitored control.
- Applies to: io-mon architecture.md § 3 (the "A trapped call runs as it would unmonitored" bullet); reprobuild-pm issues/2026-11-20-a-trapped-inline-syscall-runs-inside-the-trap-handler-so-a-signal-it-raises-sees-the-shim-context.md; inbox d007 Q1.
- Drafted wording (unchanged from `Q-905.md`):

  > **A trapped call runs as it would unmonitored.** A call whose effect lives in the interrupted context (`rt_sigprocmask`, `rt_sigreturn`, `sigaltstack`, `rt_sigsuspend`, `rt_sigtimedwait`, a signal the caller sends to itself, and a blocking call a signal can interrupt) is never issued inside the handler: the handler does its pre-call bookkeeping and returns to a resume stub of the trapped site, which issues the call in the program's own context and traps again to record the result. Every other call is replayed in the handler, which writes its result back into the interrupted context. A `clone` or `clone3` that names a child stack goes through the stub for the reason below.

### Q-906 — the injector owns a parked Windows child through a kill-on-close park job (2026-11-30)

- Decision: before resuming a child into the `EB FE` park, the injector assigns it to its own job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and holds the only handle, so the child dies with the injector instead of spinning.
- Applies to: nim-stackable-hooks docs/windows-borrowed-call-deadline.md § "Relation to the stranding record"; reprobuild-pm issues/2026-10-20-windows-entry-park-strands-a-spinning-child-when-the-injector-dies.md; inbox d007 Q2.
- Drafted wording (unchanged from `Q-906.md`):

  > The injector owns a parked or borrowed child for exactly the window in which its entry bytes are not the image's own. Before it resumes the child into the park, it assigns the child to a park job of its own with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, and it holds the only handle to that job. Once the entry bytes are restored (`releaseEntryPark`, `detachBorrowedChild`), it clears the limit, and the child lives on as any other member of the tree. An injector that dies inside the window closes the job's last handle, and the child ends with it instead of spinning on `EB FE`.

### Q-801 — in remote mode the device parks a session waiting out a limit (2026-11-30)

- Decision: RAR-AREQ8's park-until-reset holds in remote mode; the proxy answers with a durable `park` intent and the
  device daemon parks the session `Dormant` and resumes it at the reset on the same account.
- Applies to: agent-harbor `specs/Remote-LLM-Proxy-Account-Selection.md` § Runtime switching and wait-out (the "wait
  out, park" bullet), `specs/Credentials-Management.md` RAR-AREQ8, the record
  `issues/2026-11-30-rar-areq8s-park-until-reset-is-delivered-neither-in-remote-mode-nor-for-daemon-executed-tasks-while-its-sections-are-marked-implemented.org`
  (its daemon-task half needs no decision), inbox d001 Q1.
- Drafted wording (unchanged from `Q-801.md`, replacing the "wait out, park" bullet):

  > **wait out, park:** a wait-out the hold cannot serve, with no permitted alternate, is answered with
  > `waiting_for_limit_reset` carrying a `park` intent (`reset_at_ms`, the binding generation); the device's daemon
  > parks the session `Dormant` and resumes it at the reset on the same account through the `Dormant` delivery path,
  > and a repeated intent for the same generation changes nothing. With a permitted alternate the session switches
  > (Q114).

### Q-805 — `--auto-answer none` consents to nothing; a new value permits only `continue` (2026-11-30)

- Decision (operator: "We can have a separate setting level that allows only continue. none consents to nothing"):
  not the recommendation. `none` leaves every `ConsentBoundary` flag `false`, `allow_continue` included, so the
  Manager never steers a `none` session. A new category value permits only `continue`. **The name `continue` is a
  proposal**, chosen because `--auto-answer` is a set of category values (Agent-Question-Automation.md § Category
  values), so the new level is a category, not a separate level. Proposal for how `continue` composes: every other
  category implies it, so a set that names any category also allows `continue`.
- Applies to: agent-harbor `specs/Agent-Question-Automation.md` § Category values and § Mapping onto
  `ConsentBoundary` (lines 191-250 on agents); `specs/REST-Service/API.md` § "A Manager's credential and the
  session's consent" (its sentence already says `none` takes no Manager act, so it gains only the new value);
  `specs/Manager-Agent.md` FM-AREQ52; the `ConsentBoundary` compilation (`QuestionAutomationMode::apply_to` and the
  resolver); the record
  `issues/2026-11-30-the-evaluation-scheduler-lets-the-manager-continue-a-session-with-no-manager-block-which-fm-areq52-says-takes-no-manager-act.org`,
  inbox d002 Q3. Check line 274 ("`continue` is allowed under every `--auto-answer` set") and every other text that
  says the same.
- Drafted wording, Agent-Question-Automation.md § Category values, a new row:

  > | `continue` | The Manager may urge the session on with a `continue` that decides nothing. Every other category implies it. |

  and the `none` row reads "Shorthand for the empty set: no category, not even `continue`." In § Mapping onto
  `ConsentBoundary`, the last table row maps `continue` (or any other category) to `allow_continue`, and the
  paragraph after the table becomes:

  > `all` sets every flag. `none` sets every flag `false`, `allow_continue` included: the Manager takes no act on a
  > `none` session, not even `continue`. `--auto-answer continue` sets only `allow_continue`: the Manager may urge
  > the session on, and it answers no question, approves no gate, resolves no feedback and makes no product decision.

  API.md, the consent paragraph:

  > A session with no block, an empty set or `none` takes no Manager act at all, a bare `continue` included. A
  > session whose set is `continue` takes only `continue`: a prompt that urges the session on and decides nothing
  > ([Agent-Question-Automation.md § Category values](../Agent-Question-Automation.md#category-values)).

### Q-806 — a consultation inside a recorded session belongs to that session's audience (2026-11-30)

- Decision: an `ah ask` consultation run inside a recorded coding session is part of the session's recording and
  visible as the session is; FSA12's member-only rule covers consultations outside a recorded session.
- Applies to: agent-harbor `specs/Encrypted-Chat-History-Database.md` FSA12 Visibility and §5.2; the record
  `issues/2026-11-30-an-ah-ask-consultation-is-promised-to-its-member-only-and-is-also-recorded-in-the-team-visible-coding-session.org`;
  inbox d002 Q4.
- Drafted wording (unchanged from `Q-806.md`, FSA12 Visibility):

  > - **A member's chats** are visible to that member only. That covers backfilled chats, `ah ask` consultations run
  >   outside a recorded session, the adapter sources' conversations, and their sync state. ... A consultation run
  >   inside a recorded session is part of that session's recording (§5.2) and is visible as the coding session is.

### Q-807 — `oracle-consensus` without a quorum: a configurable strategy, the human fallback as a race (2026-11-30)

- Decision (operator: "Add configuration knobs - alert, fallback to human, keep retrying periodically are possible
  strategies. fallback to human should be a race. If the provider is back before the human sees the item, the agents
  can settle it and it will be removed from the inbox."): not the recommendation.
- **Proposals, for the session to keep or rename:** the knob `question_automation.no_quorum` (REST
  `manager.questionAutomationNoQuorum`), values `retry`, `alert`, `human`; default `retry`. The default follows from
  the mode's own contract, "The human Inbox is never used" (Agent-Question-Automation.md § Question automation mode),
  which `retry` and `alert` keep and `human` relaxes by explicit choice. "Seen" is the Inbox's existing viewing signal:
  a viewing heartbeat for the item's session ([API.md § Viewing heartbeat](../REST-Service/API.md#viewing-heartbeat))
  received after the item entered the Inbox.
- Applies to: agent-harbor `specs/Agent-Question-Automation.md` § Question automation mode (the `oracle-consensus`
  row: "The human Inbox is never used" becomes "unless `no_quorum` is `human`"), the workspace configuration and the
  per-task REST field, the Inbox's withdrawal of an item, the record
  `issues/2026-11-30-oracle-consensus-answers-through-a-coordinator-oracle-fm-areq22-replaced-and-a-single-manager-answers-under-its-label.org`,
  inbox d002 Q5.
- Drafted wording, after the mode table:

  > When fewer than `min_review_vendors` model families can be reached, or their answers do not agree, the question
  > is handled as `question_automation.no_quorum` says. `retry` (the default) holds it: the session waits `blocked`
  > with the reason `oracle_quorum_unavailable` or `oracle_disagreement`, and the forks try again periodically.
  > `alert` does the same and also notifies the operator that a zero-human question is held. `human` races the
  > operator: the question enters the human Inbox while the forks keep trying, and if they reach a quorum before the
  > operator has seen the item (a viewing heartbeat for its session after it entered the Inbox), they answer it and
  > the item is withdrawn from the Inbox. Once the operator has seen it, the forks stop and the operator answers.

### Q-008 — records waiting on a decision count toward the bundle's bound (2026-11-30)

- Decision: with Q-001's per-bundle bound, a bundle's records that wait on a decision count toward it as records that
  wait for a test do. Each provisional record names the bundle (cluster) whose review filed it.
- Applies to: agent-harbor `specs/Fleet-Balance/Issue-Hunting-Campaigns.md` (lines 323-336; the per-tracker limit of 5
  for records awaiting a decision goes), `ah-lib/guides/Provisional-Issues.md` (lines 323, 383), and the campaign's
  filing brief.
- Drafted wording (unchanged from `Q-008.md`, appended to the Q-001 sentence):

  > A record of that bundle that waits on a decision counts toward the bound as one that waits for a test does: a finding
  > is addressed only when its test or its decision has been given.

### Q-940 — a proxied turn without a usage report is charged an estimate from the request (2026-11-30)

- Decision: option (a); caps stay hard.
- Applies to: agent-harbor `specs/Spend-Circuit-Breakers.md` § "Boundary 1" item 3 and § "Database Tables"
  (`usage_state` on `spend_ledger_entries`), `crates/llm-api-proxy/src/spend_gate.rs` (`settle`), the record
  `issues/2026-11-30-a-proxied-turn-that-ends-without-a-usage-report-is-never-written-to-the-spend-ledger.org`, inbox
  d034 Q1.
- Drafted wording (unchanged from `Q-940.md`):

  > **Attempts with unknown usage.** Before forwarding a turn, the proxy records a pending entry for its `request_id`. The entry carries an estimate made from the request: its input, counted locally and priced at the input rate, plus its `max_tokens` priced at the output rate. Settlement with the final usage replaces the estimate. A turn that ends without one (the stream breaks or is abandoned, the upstream fails after generating, the proxy stops) keeps the estimate as its cost, marked `usage_unknown`, and that cost counts against every cap. A proxy that starts settles the pending entries it left as `usage_unknown`.

  and § "Database Tables" adds `usage_state TEXT NOT NULL` (`settled` | `pending` | `usage_unknown`) to
  `spend_ledger_entries`.

### Q-951 — daemon development runs a root-owned copy per worktree (2026-11-30)

- Decision (operator: "I like the idea of a root owned per-worktree copy. Then the amount of interactive sudo
  required is for refreshing the build. The rare sessions that need to work on the daemon itself will be given broader
  sudo rights to be able to rebuild it"): each worktree has a root-owned installed copy of the daemon, and `NOPASSWD`
  names only that copy; refreshing it from a new build takes interactive sudo; only sessions that work on the daemon
  itself get broader sudo rights.
- **Proposals, for the session to keep or change:** the per-worktree path is keyed by a hash of the worktree's path,
  as the test daemon's socket directory already is (`agent-harbor-<hash>`); the broader rights are a separate sudoers
  drop-in that the operator installs for a named session and removes when it ends.
- Applies to: agent-harbor `scripts/dev/setup-daemon-dev-sudo.sh`, `docs/development/daemon-development.md` ("What
  Gets Passwordless Access?"), the `restart-daemon-dev` recipes, the record
  `issues/2026-11-30-the-daemon-development-sudoers-rule-grants-passwordless-root-through-a-binary-path-the-developers-own-build-writes.org`,
  inbox d039 Q1.
- Drafted wording (the guide's "What Gets Passwordless Access?"):

  > Only each worktree's installed copy of the daemon,
  > `/usr/local/libexec/agent-harbor-dev/<worktree-hash>/ah-fs-snapshots-daemon`, with the arguments
  > `just restart-daemon-dev` passes, runs without a password. `just setup-daemon-dev-sudo` creates that directory
  > and its `NOPASSWD` rule once per worktree. `just restart-daemon-dev` refreshes the copy from a new build with
  > `sudo install -o root -g wheel -m 0755`, which asks for your password. No `NOPASSWD` rule names a file you can
  > write. A session that works on the daemon itself, and so must rebuild and reinstall it without a prompt, is given
  > broader sudo rights by the operator for that session only, through a separate sudoers drop-in removed when the
  > session ends.

### Q-967 — ReproOS anti-replay records live in their own forward-only subvolume (2026-11-30)

- Decision: option 1; one more subvolume or mount on btrfs bases.
- Applies to: reprobuild-specs `spec/ReproOS-Add-On-Mode.md` §5.1 and §9.1, the record
  `issues/2026-11-30-booting-an-older-root-snapshot-rewinds-the-agents-anti-replay-state-with-etc.md`, inbox d046 Q2.
- Drafted wording (unchanged from `Q-967.md`, §5.1):

  > `/var/lib/repro` stays in the root subvolume, so booting an older snapshot rolls the add-on's state back together with `/etc`, except the agent's anti-replay records: the sequence floor, the last accepted `issuedAt`, the quarantine and the pause marker (§9.1) live in `/var/lib/repro-hwm`, a subvolume of its own outside every root snapshot. They only move forward, and an agent that finds them ahead of the generation it booted reports it and applies only above them.

### Q-968 — the Anywhere acknowledgement covers the projected service transitions (2026-11-30)

- Decision: option 1, falling back to a second acknowledgement only when the live plan differs.
- Applies to: reprobuild-specs `spec/ReproOS-Add-On-Mode.md` §6.5.3 step 4 and step 5, §7.1; the record
  `issues/2026-11-30-the-anywhere-acknowledgement-pins-the-profile-text-not-the-service-transitions-the-apply-will-make.md`;
  inbox d046 Q3.
- Drafted wording (unchanged from `Q-968.md`, §6.5.3 step 4, appended):

  > It also covers the transition list of the §7.1 plan that step 5 would make, computed against the preflight's
  > observed units, and step 5 computes the §7.1 plan again before it applies: when its plan id differs from the
  > projection, step 5 stops, prints both, and applies only after the operator acknowledges the new plan id.

### Q-953 — a compromised evidence shipper's drops are detected by sequence gaps (2026-11-30)

- Decision: option 1; T64 becomes a controlled threat with a new control and detector.
- Applies to: reprobuild-specs `spec/ReproOS-Add-On-Mode-Threat-Model.md` §6 T64, §8 (DET-6 row), §9 (a new detector
  row), and the record format in §10.4 (check first whether it already carries a host-assigned sequence); the record
  `issues/2026-11-30-a-compromised-evidence-shipper-can-drop-chosen-records-while-it-heartbeats-and-nothing-detects-it.md`;
  inbox d040 Q1.
- Drafted wording (unchanged from `Q-953.md`): T64's last cell becomes

  > **Controlled** by C1xx: the root writer that creates an evidence record gives it the host's next sequence number
  > before the shipping unit can read it, and the sink raises DET-AO-1x on a gap, on a reused number, or on a number
  > unacknowledged past its bound. A compromised shipper can delay every record, but it cannot drop a chosen one
  > unseen.

  A new §9 row reads "DET-AO-1x | Evidence gap | a host's evidence sequence skips or repeats a number, or a number
  stays unacknowledged past its bound | alert; the host's evidence stream is incomplete from that number on", and the
  §8 DET-6 row also names C1xx.

### Q-936 — publication is judged against the push's team audience (2026-11-30; a design for the spec owner)

- Decision (the operator's design, verbatim in `Q-936.md`): the workspace metadata models which teams can read
  which repositories; when a commit is pushed to a team repository, the pinned siblings must sit on repositories
  the same team can read. Developers may belong to several teams, and the teams' repository sets may overlap.
- **Status: a design that needs the reprobuild-pm spec owner.** Nothing below is approved spec text. The operator
  answered both sub-choices on 2026-11-30 (Q-936a, Q-936b; see the end of this entry).
- Applies to: reprobuild-pm `spec/Unified-Locking-And-Hooks.md` (the deferral rule's definition of "published",
  and § 9 Publication Contract), `spec/Nix-Flake-Coexistence.md` § 3.1a item 5, `spec/CLI/push-hook-publication-protocol.md`
  (the `unpublished` stage), `spec/Workspace-Manifests.md` (a new `team` fragment), reprobuild's
  `flakeClassifyPublication`, and the record
  `issues/2026-11-30-publication-is-proven-by-a-ref-of-any-remote-so-a-lock-can-pin-a-commit-only-a-fork-holds.md`.
- Proposed metadata: one new fragment kind beside `repos/` and `url-prefixes/`, authored by humans in the workspace
  metadata repository.

  ```toml
  # teams/<team>.toml
  schema = "reprobuild.workspace.team.v1"

  [team]
  name = "agent-harbor-core"
  # what this team can read: url-prefixes and single repos; sets of different teams may overlap
  reads = ["url-prefix:agent-harbor", "url-prefix:metacraft-labs", "repo:infra"]
  ```

  A remote's **audience** is the set of teams whose `reads` cover its URL, and `public` names every reader.
  Membership is not needed by the rule, because the gate judges the destination's audience, not the pusher. A
  developer in several teams only has more remotes they can push to.

- Proposed gate rule (replacing "reachable from a remote-tracking ref"):

  > A sibling commit is **published for a push to remote R** when, for every team in R's audience, the commit is
  > reachable from a remote-tracking ref of a remote that team can read. A push to a public remote therefore needs
  > every sibling on a public remote, which is the tier-isolation invariant (§ 3) restated. When the metadata
  > declares no teams, the rule is the canonical-remote rule: the commit must be reachable on the remote whose URL
  > matches the identity the lock records. A push to a remote the metadata does not describe (a personal or
  > otherwise undeclared remote) is not gated for sibling publication: the gate may print a notice and does not
  > refuse (Q-936b).

- What the lock records: unchanged. A pin keeps its repository identity and commit. The 2026-11-02 decision ("A pin
  records its commit and no branch; lock bytes do not depend on remote-tracking refs", `Unified-Locking-And-Hooks.md`
  § 14) rules out recording which remote proved publication. Consumers fetch through the identity, and when teams
  use different remotes for one repository, each team resolves the identity through its own url-prefix mapping
  (sub-choice Q-936a).
- **Q-936a, answered 2026-11-30: each team its own remote** (not the recommendation). Each team resolves the lock's
  repository identity through its own url-prefix map; the workspace metadata grows a per-team rewrite (the `[team]`
  table above gains the url-prefix rewrites that apply to that team), and the gate checks one remote per team: the
  remote the team's map resolves the identity to.
- **Q-936b, answered 2026-11-30: a remote the metadata does not describe is not gated.** The operator: "I think we
  can raise the gate in this situation. The gate aims to protect the teams. If I push to a personal repo, I probably
  know what I'm doing". A push to such a remote is not gated for sibling publication; a notice is fine, a refusal is
  not. The gate rule above already reads this way.

### Q-939 — Administrators only (2026-11-30)

- Decision: the ReproOS `development` activity puts only administrators in the root-equivalent `docker` group, not every declared user.
- Applies to: `questions/inbox/d033.md` Q4 (spec/ReproOS-Configuration-Architecture.md §4.2; issues/2026-11-30-the-development-activity-puts-every-declared-user-in-the-root-equivalent-docker-group.md). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-939.md`:

  **Recommendation.** 1. Drafted replacement for the `groups:` block and its bullet:

  ```nim
    groups:
      "docker":
        members: profile.administrators   # root-equivalent: administrators only
  ```

  > - `groups:` — system group membership rules. `profile.users.keys` reads every user declared in the importing `system.nim`'s `users:` block; `profile.administrators` reads those of them marked administrator. A group that confers root-equivalent control (the privileged groups of [ReproOS-Add-On-Mode.md](./ReproOS-Add-On-Mode.md)) is given only to administrators, and the plan lists each such membership as an administrative grant.

  Record: `reprobuild-pm/issues/2026-11-30-the-development-activity-puts-every-declared-user-in-the-root-equivalent-docker-group.md`.

### Q-947 — §8: hard-fail (2026-11-30)

- Decision: an unrecorded macOS counter read during replay hard-fails, as MCR-Cross-Mode-Replay-Core §8 requires; the emulator does not answer it from its progress model.
- Applies to: `questions/inbox/d036.md` Q1 (MCR-Cross-Mode-Replay-Core.md §8; MCR-CPU-Identity-Reads-macOS.md §7; issues/2026-11-30-the-macos-emulator-answers-an-unrecorded-counter-read-…). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-947.md`:
  - **Drafted wording for (a)**, replacing §7's replay bullet: "**Replay (emulator).** A counter read is served when the executing thread's next recorded counter read is at this instruction. A counter read with no record at this instruction stops the replay by name (Cross-Mode §8)." and replacing the record bullet's last sentence: "At the rendezvous the counter sites, like the CPU-identity sites, get islands, so every later read is recorded on the reading thread's stream."

### Q-960 — Bounded queue, whole frames (2026-11-30)

- Decision: a non-blocking RunQuota observation send queues whole frames in a bounded queue and drops (and counts) an observation when the queue is full, never a partly written frame; one connection per session keeps its ordering, and the Windows pipe gets an overlapped write.
- Applies to: `questions/inbox/d043.md` Q2 (issues/2026-11-29-an-observation-send-must-not-block-but-the-only-way-to-drop-a-partly-written-frame-closes-the-lease-connection.md). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-960.md`:

  **Drafted wording (a)**, for Observation-Store § Write Path, after "drops the observation and is counted":

  > The client queues observations in a bounded buffer that a writer of its own drains; the writer finishes every frame it has started, so only a frame not yet started is dropped, and control frames are never queued behind a stalled observation. On Windows the pipe write is overlapped and bounded the same way.

### Q-964 — Keep a session search (2026-11-30)

- Decision: the task page activity feed keeps an in-session search, because a virtual list hides unrendered rows from the browser's own find.
- Applies to: `questions/inbox/d045.md` Q1 (specs/Design-System/WebUI/activity-feed-gui.md FST-B-56; activity-feed.md FEED-78; modals-and-popups.md POP-34). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-964.md`:

  **Recommendation:** 1. Drafted wording, a new requirement in activity-feed-gui.md after FST-B-55:

  > **FST-B-58 Search within the session.** Ctrl+F or `/` in the feed opens the search bar of POP-33. It matches over all of the session's events: the members of collapsed groups and the rows that the current GUI style or verbosity hides count too. Each match has a stable id (the event id and its offset). Moving to a match expands its group, scrolls its row into the virtual list's window, and highlights the match with the token; Escape closes the bar and returns focus to the row it came from. "N of M" counts matches, not rows.

  FEED-78 then says "Ctrl+F / `/` opens the session search (FST-B-58)", POP-33 names the bar without the deleted component, and §9 lists the new stories.

### Q-938 — a ReproOS image names a credential file; the hash stays outside the build (2026-11-30)

- Decision: option 1, the NixOS `hashedPasswordFile` model. Generations name a credential file that activation
  reads; an encrypted-secret provider (as agenix or sops-nix do) may supply it; no password hash enters a
  content-addressed build or a generation, and a rollback keeps the current password.
- Applies to: the reprobuild-pm record
  `issues/2026-11-12-the-image-recipe-puts-the-user-password-hash-into-the-content-addressed-build.md`, the ReproOS
  image recipe and its generation format (`pwh=<hash>` goes), inbox d033 Q3. Prior art:
  <https://github.com/NixOS/nixpkgs/blob/nixos-unstable/nixos/modules/config/users-groups.nix>.

### Q-971 — a 403 suspends the enrolled workspace file's trust (2026-11-30)

- Decision: option 1. While the server refuses the caller (403), this machine's enrollment record grants the
  workspace file no trust; the next answer that serves the caller restores it.
- Applies to: agent-harbor `specs/Workspaces.md` § "Where enrollment state lives"; the record
  `issues/2026-11-30-the-cached-db-workspace-layer-is-shared-between-accounts-and-survives-a-403-that-refuses-the-caller.org`
  (an addendum, with a unit test beside `classify_error`'s); inbox d047 Q1.
- Drafted wording (unchanged from `Q-971.md`; replaces the sentence "A stale answer never changes the enrollment
  record ..."):

  > A stale answer never changes the enrollment record (it already holds what the server last said), so the workspace
  > file's trust stays what it was. An answer that refuses the caller access to the workspace (403) suspends it
  > instead: while the server refuses, this machine's record grants the workspace file no trust, and the next answer
  > that serves the caller restores it.

### Q-979 — Shipped one is 2, CKF-3 is 3 (2026-11-30)

- Decision: the `filemap.bin` layout that ships today is version 2, and the CKF-3 layout becomes version 3.
- Applies to: `questions/inbox/d052.md` Q3 (issues/2026-11-30-filemap-bin-is-laid-out-three-ways-and-version-2-names-two-different-layouts.md; MCR-Portable-Trace-Format.md; CTFS-Binary-Format.md §3.7). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-979.md`:

  **Drafted wording (option 1).** `MCR-Portable-Trace-Format.md` §"filemap.bin" header:
  `version: u16 = 2`, then a paragraph: "Version 3 (CKF-3, written from CKF-5 with the bundled-file
  family) differs in two places: `ctfs_name` is `reserved: u64`, which MUST be zero, and a
  `DebugSymbol` entry's `binary_ref` is the 0-based index of its binary's entry. Readers refuse every
  other version, naming it." `CTFS-Binary-Format.md` §3.7 becomes one paragraph: "`filemap.bin`'s
  layout is `MCR-Portable-Trace-Format.md` §"filemap.bin"; this catalogue writes version 3." Every
  "`filemap.bin` version 2" in §2, in CKF-3/CKF-5 and in `MCR-Memory-Page-CAS.milestones.org` that
  means CKF-3's change reads "version 3".

### Q-946 — Cooperative program (2026-11-30)

- Decision: the recorded program is trusted not to attack the in-process recorder: the recorder is a fidelity mechanism for cooperative programs, and integrity against a hostile program is not a recorder property; this is stated once in Multi-Core-Recorder.md.
- Applies to: `questions/inbox/d035.md` Q4 (Multi-Core-Recorder.md (trust boundary); MCR-Linux-Instruction0.md §3.2; MCR-Ring-Drain-Modes.md §3.4). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-946.md`:

  **Recommendation:** option 1. **Drafted wording** (`Multi-Core-Recorder.md`, a short subsection under the recorder architecture):

  > **Trust boundary.** The recorder runs inside the recorded program and shares its address space
  > and privileges. It records programs that do not attack it: a program that writes recorder memory,
  > rings, descriptors or signal state gets a trace with no guarantee. The controller still checks
  > every offset, length and publication counter it reads from a ring against its own mapping, so a
  > corrupt ring fails the recording and never the controller. Isolation between users is provided
  > outside the recorder: each hosted recording runs in its own VM or sandbox, and traces are stored
  > per tenant (`MCR-Memory-Page-CAS.md` §4.1).

### Q-992 — Absolute floor (2026-11-30)

- Decision: the partner pricing floor is absolute: a commission-funded promotion may not take the bundle below it, and Partner-funded discounts on the AH portion come only from the Partner's commission share and stay above the floor.
- Applies to: `questions/inbox/d059.md` Q1 (contracts/03-Partner-Agreement.md §5.2, §5.4; contracts/15-Schedule-F-…md §8; specs/Platform-Partner-Program.md goal 3). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-992.md`:

  **Drafted wording (option 1).** Schedule F § 8 paragraph 2 is removed. PA § 5.4, last sentence: "Partner-funded discounts applied to the AH portion are permitted only if funded entirely from Partner's commission share and only while the discounted Bundled Offering still satisfies Section 5.2; the Commission to Schelling Point continues to be computed on the undiscounted Schelling Point–published price." Decision Log #1 rationale: "`≥` (parity allowed: at parity the customer pays the same as buying directly, never less)". E9 item 6: "your uplift must be at least the standalone AH price, so customers never pay less for Agent Harbor through you than directly."

### Q-995 — From receipt; one miss per ticket (2026-11-30)

- Decision: every SLA target runs from the ticket's receipt (a reclassification changes which severity's targets apply, not when they started), and a ticket counts as at most one SLA miss.
- Applies to: `questions/inbox/d059.md` Q4 (contracts Schedule G §4.1, §9; PA §9.2, §9.6). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-995.md`:

  **Drafted wording.** Schedule G § 4.1, second sentence: "Every target runs from the ticket's receipt; a reclassification under § 4.2 changes which severity's targets apply, not when they started." New § 9.3: "An SLA miss is a ticket that missed at least one of its targets; a ticket counts once toward § 9.2 however many of its targets it missed." PA § 9.2 points at Schedule G § 4 instead of restating the clock.

### Q-934 — Bind the target (2026-11-30)

- Decision: an approval binds the exact target it approved (integration action, Extension, credential), recorded on the proposal at creation; a proposal whose target changed is not executed under the old approval.
- Applies to: `questions/inbox/d028.md` Q1 (specs/Department-SaaS-Connectors.md § Approval Proposals; specs/REST-Service/API.md § Proposals). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-934.md`:

  **Drafted wording for option 1** (to append to § Approval Proposals,
  "Execution"):

  > A proposal records its **target** when it is held: the integration action
  > registered under the tool's name (its name and a digest of its URL and
  > headers), or the connector Extension's id and manifest digest, and the name
  > and vault version of each executor credential the call would use. `ah
proposals show` prints the target, and an approval approves that target.
  > Before every send the server compares the target with what its store and
  > vault hold; a difference refuses the send before anything is claimed (`409`,
  > receipt `dispatch_failed`, reason naming what changed), and the proposal
  > can only be rejected.

### Q-935 — Bound session and deciders (2026-11-30)

- Decision: a proposal's receipt is readable only by the session the proposal is bound to and by its deciders, not by any caller of the tenant.
- Applies to: `questions/inbox/d028.md` Q2 (specs/REST-Service/API.md § Proposals; specs/CLI/proposals.md). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-935.md`:

  **Drafted wording for option 1** (to append to
  `specs/REST-Service/API.md` § Proposals, with a pointer from
  `specs/CLI/proposals.md` § `ah proposals show`):

  > A proposal, its receipt included, is readable by the session it is bound to
  > and by the people who may decide it (the category's escalation chain and its
  > grant holders). Any other session's `GET` answers `404`, and `list` omits
  > the proposal.

### Q-937 — Real PITR (2026-11-30)

- Decision: the PostgreSQL deployment promises real point-in-time recovery: physical base backups plus archived WAL.
- Applies to: `questions/inbox/d032.md` Q1 (deploy/postgres/BACKUP-SETUP.md; docs/PostgreSQL-Backup-Recovery.md § PITR). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, from `Q-937.md` (`deploy/postgres/BACKUP-SETUP.md`, a new section "Base backups and WAL"):

  > Point-in-time recovery starts from a physical base backup and replays archived WAL up to a recovery target. A
  > base backup is taken with `pg_basebackup -D - -Ft -X none` daily, and its label, start and stop LSN and timeline
  > are stored beside it. WAL is kept from the start LSN of the oldest retained base backup; deleting a base backup
  > releases the WAL before the next one, never by age alone. SQL dumps (`pg-backup.sh --type=full|tenant`) are
  > exports: they restore a database as of the dump and cannot be the base for WAL replay. A restore test unpacks
  > the newest base backup into an empty data directory with `restore_command` and `recovery_target_time` set to a
  > time after the base backup, and checks a row written after it.

  and in `docs/PostgreSQL-Backup-Recovery.md` § PITR step 4: "Restore the newest base backup taken before the target
  time (`tar -xf` into the empty `PGDATA`); never a SQL dump."

### Q-941 — Confine, with an audited opt-out (2026-11-30)

- Decision: granting a source restricted to some LLM accounts confines the session's other egress to match by default; the user may accept open egress explicitly for that grant, and the acknowledgement is audited.
- Applies to: `questions/inbox/d034.md` Q2 (specs/Sensitive-Data-Sources.md (SDS-AREQ3, SDS-AREQ4)). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-941.md`:

  **Drafted wording (for (c)),** a new paragraph in § "Session availability: three conditions, all required":

  > **Egress of a governed source.** A source whose `allowed-accounts` or `allowed-providers` narrows the LLMs that may read it is granted only to a session whose sandbox profile confines network egress to those LLMs' endpoints and an explicit allowlist. A grant to a session with wider egress is refused, naming the source and the profile, unless the grant carries `accept-open-egress = true`. That flag is shown at the grant and audited with it, and it says that the session can send the source's content outside its allowed LLMs.

  The example comment would read: `# only the self-hosted model may read it; the session's egress is confined to match`.

### Q-943 — Snapshot is optional (2026-11-30)

- Decision: a snapshot is an opportunity, not an obligation: a barrier that some live thread cannot reach without running past its next ordered point is not taken; the recorder releases it at once and records the snapshot as unavailable.
- Applies to: `questions/inbox/d035.md` Q1 (MCR-Snapshot-Lockstep-Soundness.md §2.2). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-943.md`:

  **Recommendation:** option 1. **Drafted wording** (replace the last sentence of §2.2 step 2 and add to step 3):

  > A barrier is taken only where every live thread can reach it without leaving a recorded position. When turn T comes and a live thread is inside a syscall, or has no ordered point before T, the barrier at T is released at once and the run records `snapshot unavailable at T`; the comparison at T then has no verdict, and a gate counts it as not run, never as equal. No wall-clock timeout is involved: whether a thread is inside a syscall is known from the recorder's own syscall-entry and -exit points.

  Gap record if accepted: the scheme is unbuilt and its §2 barrier is out of scope for SLS-1 (§6); the ledger draft `F17` in `ledger-waiting.json` becomes the issue to file when a provisional place frees, or the line goes into the SLS milestone that builds §2.

### Q-948 — History survives departure (2026-11-30)

- Decision: a departed member's public badge keeps counting their work in the organization they left; the organization's existing opt-out covers organizations that object.
- Applies to: `questions/inbox/d037.md` Q1 (specs/Public-Telemetry-Badges.md § Badge Scope Across Organizations). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-948.md`:
  - **Drafted wording (option 1)**, to replace the last two sentences of § "Badge Scope Across Organizations":
    > To serve a badge there, the service reads the owner's sessions in every organization the owner has had a session in (recorded in the owner's badge projection while they are a member, and kept after they leave), each in that organization's signed request transaction. A former member's sessions keep feeding their badge until the organization opts out or the owner hides it. No attribution row grants a session read by itself.

### Q-945 — write an MCR spec on recording shared memory (2026-11-30)

- Decision (the operator's words): "We need to write a spec that covers these techniques and provides guidelines for
  the agents working on MCR. We have also developed some techniques on our own as well". No option of Q-945 is
  applied yet; the new spec settles it.
- Work item for a spec-writing session in codetracer-specs (`spec/Recording-Backends/Multi-Core-Recorder/`):
  - Scope: one spec on recording and replaying shared memory under MCR: which objects can be recorded soundly and
    how (private, recorded-writer and served classes), how an unrecorded writer is detected and what follows, and
    guidelines for agents working on MCR (which technique applies to which object kind: memfd, `/dev/shm`, file
    mappings, device mappings, Windows sections).
  - Sources: the rr paper, O'Callahan et al., "Engineering Record And Replay For Deployability", USENIX ATC 2017
    (<https://www.usenix.org/conference/atc17/technical-sessions/presentation/ocallahan>), its shared-memory section;
    CodeTracer's own techniques in `MCR-Joint-Replay.md` § 2.3 (P/R/X classes, promotion) and § 4-5 (the backstop,
    shared turns), `MCR-Linux-Instruction0.md` XW-3 (lease and watch rule); the record
    `issues/2026-11-26-a-shared-memory-object-another-process-writes-records-without-a-refusal.md` and its probes.
  - The conflict to reconcile: `MCR-Joint-Replay.md` § 2.3 ("P or R → X. Something shows an unrecorded writer:
    another opener of the file, by the XW-3 lease and inotify rule; ...") keeps recording, while
    `MCR-Linux-Instruction0.md` XW-3 ("the recording is refused by name at the next check") refuses for the same event,
    and both detect it only after the fact. The finding's three options (`Q-945.md`) are the inputs.
  - The existing specs then point to the new one; no text in them duplicates it.

### Q-950 — Lineage-scoped (2026-11-30)

- Decision: a registered command's SDK token changes operations and runs only within its own lineage; a command that needs to signal a sibling declares it.
- Applies to: `questions/inbox/d037.md` Q3 (specs/Graph-Workflows.md § Workflow runs). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-950.md`:
  - **Drafted wording (option 2)**, replacing "creates, cancels, resumes and reconciles operations, delivers wait events, and starts and cancels runs":
    > creates operations and starts runs, each of which inherits its path (above), and cancels, resumes, reconciles and delivers wait events only to operations and runs within its own lineage; acting on another lineage needs a `crossRun` capability the run's definition declares for that target, and every reconcile receipt names the execution and the evidence that resolved it.

### Q-954 — Re-establish floor first (2026-11-30)

- Decision: an add-on agent that has enrolment state but no sequence floor does not apply automatically: it first re-establishes the host's minimum sequence before applying any manifest.
- Applies to: `questions/inbox/d040.md` Q2 (spec/ReproOS-Add-On-Mode-Threat-Model.md §6 T2 (residual R2)). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-954.md`:

  **Drafted wording (option 2).** T2 becomes: "**Controlled** (C2, C59). An agent that has enrolment state but no sequence file does not apply automatically. It first obtains the host's minimum sequence from [the producer's signed recovery response / the sink's applied-sequence record], writes it as the floor, and only then reads manifests (C1xx)." R2 is then removed from §2 and T2.

### Q-955 — Fail closed when relaxing (2026-11-30)

- Decision: when the gateway cannot refresh its ratchet anchor and the pushed snapshot's rule is weaker than the stored pool anchor's, the push is rejected.
- Applies to: `questions/inbox/d040.md` Q3 (spec/Push-Gateway-Wiring-And-Policy.md §4.2 Freshness). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-955.md`:

  **Drafted wording (option 2).** Append to §4.2 "Freshness": "When the refresh fails and the pushed snapshot's rule is weaker than the stored pool anchor's, the push is rejected, and the report names the failed refresh. A stale anchor never loosens a rule; it can only keep one."

### Q-952 — a multi-tenant Manager's ACP host runs on the tenant's executor (2026-11-30)

- Decision: option (a), not the recommendation. On a hosted or multi-tenant server the long-lived Manager ACP host
  follows session placement: it runs on the tenant's executor, and the server relays its ACP stdio. The
  executor-side host mode and the relay are built now (not deferred); the host never runs on a multi-tenant server.
- Applies to: agent-harbor `specs/Manager-Agent.md` § "The long-lived ACP agent host" (Start, and a new "Where"
  item) and FM-AREQ51; `specs/Hosted-Tenant-Isolation.md` § "Hosted session placement" (cite the host);
  `notes/manager-acp-host-launch.md`; the `ah agent start` long-lived ACP mode (an executor-side variant) and a
  server-side relay; inbox d039 Q2. Needs a milestones entry for the executor host mode and the relay.
- Redrafted wording (`specs/Manager-Agent.md` § "The long-lived ACP agent host", after "Start"):

  > - **Where.** The long-lived host is placed like any session of its tenant. On a server with one tenant it runs
  >   on the server as described above. On a hosted or multi-tenant server it runs on one of the tenant's own
  >   executors ([Hosted-Tenant-Isolation.md § Hosted session placement](Hosted-Tenant-Isolation.md#hosted-session-placement)),
  >   started there by `ah agent start` in its executor-side long-lived ACP mode, and the server relays its ACP
  >   stdio over the executor's connection; the server remains its only ACP client. A multi-tenant server never
  >   starts a Manager ACP host itself.

### Q-957 — Skip the bad marker (2026-11-30)

- Decision: when a correlation marker's id does not decode, the index skips that marker (and records it) rather than freezing; later entries are still indexed.
- Applies to: `questions/inbox/d042.md` Q2 (CTFS-Correlation-Marker-Contract.md §9, §11b.2). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-957.md`:

  **Drafted wording** (§11b.2, replacing the freeze bullet):

  > - **An undecodable id is left out of the index, and the index stays complete.** The marker has no key, so no lookup can ask for it. The writer reports it loudly with its geid, and the write and close still succeed.

### Q-959 — RunQuota measures memory on the best basis each platform offers (2026-11-30)

- Decision (operator: "The best API depending on the platform and the circumstances"): a tree's memory is taken on
  the most accurate basis the platform and the situation offer, comparable to the host's used memory. RSS sums are
  never used for sizing.
- Applies to: runquota `spec/RunQuota-Observation-Store.md` § `ambient_samples` (the `self_*` bullet), runquota
  `ambient.nim` and the clients' memory reports (today RSS), the record named in `Q-959.md`, inbox d043 Q1. The
  implementation gap gets a plan item in RQE-M16 or a record.
- Windows: the Q-959 research does not cover it. The implementer chooses between the private working set and the
  private commit charge, measures it against the host's used memory, and records the choice in the spec's table.
- Drafted wording (§ `ambient_samples`, replacing the `self_*` bullet):

  > - `self_*` is the sum over concurrently live client-reported executions, each tree's memory taken on the same
  >   basis as the host total, using the most accurate basis the platform and the situation offer (table below), so
  >   that a page shared by several processes counts once in all. `foreign_*` is the residual after subtracting it
  >   from the host total. A sum of resident set sizes is never used: it counts shared pages once per mapper.
  >
  > | Platform and situation                        | Basis                                                        |
  > | --------------------------------------------- | ------------------------------------------------------------ |
  > | Linux, the tree placed in a cgroup of its own | the cgroup's `memory.current`                                |
  > | Linux, otherwise                              | the sum of `Pss` from `/proc/<pid>/smaps_rollup` per process |
  > | macOS                                         | the sum of `phys_footprint` (libproc) per process            |
  > | Windows                                       | to be chosen by the implementer and recorded here            |

### Q-961 — lane workflows stay at `@dev`; runs record the resolved commit; a manual rerun can pin it (2026-11-30)

- Decision (operator: "@dev, record resolved commit and add I way to rerun the workflow manually by pinning the
  workflow revision to a specific commit"): option 2 plus a pinned manual rerun. Callers keep `@dev`; every run
  records the reusable workflow's resolved commit in its result; a manual rerun can pin the lane to a given commit,
  so a failed tuple is rerun against the same gate.
- Applies to: codetracer `Cross-Repo-CI-Integration.md` (one owning place) and the `spec/Testing/Cross-Repo-Test-Catalog.md`
  rows XRC-PYREC-01, XRC-RBREC-01, XRC-JSREC-01, XRC-BEAMREC-01, XRC-PHPREC-01, XRC-IMG-04, XRC-SNAP-03 and
  XRC-LAUNCH-05 (they point at it); the lane workflows under `.github/workflows/`; inbox d044 Q1. The finding's second
  half (redispatching the same SHA once its trigger-SHA lock is published) is decided by this too.
- **Mechanism note for the implementer:** GitHub Actions accepts no expressions in a job's `uses:` ref
  (<https://docs.github.com/en/actions/writing-workflows/workflow-syntax-for-github-actions#jobsjob_iduses>), so a
  dispatch input cannot change which revision of the reusable workflow's YAML runs. The pin therefore acts on the
  lane's logic: the reusable workflow takes a `lane-revision` input and checks out its preflight, checkout and
  aggregation scripts at that commit, and the YAML stays a thin wrapper. If that is not enough, the implementer
  proposes another route (for example a caller-side dispatch workflow per pinned revision) and records it here.
- Drafted wording (`Cross-Repo-CI-Integration.md`, replacing the recommendation's draft):

  > A caller names a reusable lane workflow by `@dev`. Every run records, in its result, the commit its reusable
  > workflow resolved to (`lane_workflow_revision`). A lane's logic (preflight, checkout of the tuple, result
  > aggregation) lives in scripts the workflow checks out at its `lane-revision` input, which defaults to the commit
  > the workflow itself resolved to. A manual rerun (`workflow_dispatch`) may set `lane-revision` to a recorded
  > `lane_workflow_revision`, so a failed tuple is rerun against the same gate.

### Q-966 — Save, then approve (2026-11-30)

- Decision: Approve clicked during an inline edit of an AREQ card saves the edit first and then approves the card as edited; if the save fails or conflicts, nothing is approved.
- Applies to: `questions/inbox/d045.md` Q3 (specs/Design-System/WebUI/right-sidebar.md RSB-16; specs/Task-Details-Review-Sidebar.md RS-AREQ11). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-966.md`:

  **Recommendation:** 1. A reviewer who edits and then clicks Approve means to approve the edit, which is what "the card, as edited" in Manager-Agent.md suggests. Drafted wording for RSB-16, after "stay visible and enabled while editing.":

  > Approve clicked while the field holds an unsaved edit approves the card as edited: the edit is saved first, and the approval carries the saved card as its expected value; if the save fails or conflicts, nothing is approved and the failure shows on the card (RSB-17). Reject clicked while editing discards the edit.

  Gap plan once answered: a WBG milestone with the test "approve_during_an_edit_approves_the_edited_text" (control: approve with no edit).

### Q-944 — recorder memory lives in a reserved area; the recorder-internal band is retired (2026-11-30)

- Decision (operator: "When does a recorder allocates dynamic memory that must be recreated? We tend to instantiate a separate heap for the recorder which is placed in a reserved area. We assume that the reserved area is not part of the program state that must be recreated. We also try to avoid allocating dynamic memory in the recorders as much as possible."): recorder memory lives in a reserved area outside the program state that replay
  recreates, and recorders avoid dynamic allocation. A recorder-internal call that allocates outside that area is a
  defect to remove, not a result to record. The question as first asked (binding band entries to the issuing thread)
  lapses with the band.
- Applies to: codetracer-specs `spec/Recording-Backends/Multi-Core-Recorder/MCR-Recreation-API-v2.md` §1.4, §2.4 and
  the `reconstructRecintMmap` lookup (`:266-283`, `:515`); `MCR-Emulator-Replay-Contract.md` (`:3845-3853`,
  `:3930-3955`, `:4660-4672`); `MCR-Bootstrap-Determinism.md` §1A.9.7 (the reserved region captured at bootstrap);
  `MCR-Recreation-API.md` owner decision #6; the macOS recorder hooks; inbox d035 Q2. The follow-up session first
  inventories which macOS hook allocations (stubs, allocation regions) fall outside the reserved area.
- Drafted wording (a short subsection in `MCR-Emulator-Replay-Contract.md`, beside the bootstrap capture of the
  injected apparatus; for the session to place):

  > **Recorder memory.** The recorder's own memory (its heap, stubs and allocation regions) lives in a region it
  > reserves at bootstrap. The region is not program state: replay does not recreate it from recorded results, and
  > the bootstrap places it at its captured address. Recorders avoid dynamic allocation; what they allocate comes
  > from that region. A recorder-internal call that maps memory outside the region is a defect, not a recorded
  > event, so no recorder-internal band exists.

### Q-970 — One host per user (2026-11-30)

- Decision: a user gets one ReproOS integration host, not one per desktop session; each desktop session's consent surface binds to it, and every session records the desktop it was created from.
- Applies to: `questions/inbox/d046.md` Q5 (spec/ReproOS-Agent-Integration-Protocol.md § Parties; milestones/ReproOS-Agent-Harbor-Integration M0). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-970.md`:
  - Drafted wording (§"Parties", host row, "Runs as"): "The desktop user, one instance per user; each desktop session's consent surface binds to it, and every session records the desktop it was created from. A surface shows and cancels only its own desktop's sessions."

### Q-972 — Machine-checked known failure (2026-11-30)

- Decision: while nim-shm-lease case B is undecided, the nim-shm-queue downstream lane treats exactly that one failure as known, checked by machine, and every other failure still gates promotion.
- Applies to: `questions/inbox/d048.md` Q1 (spec/Test-Designs/Shm-Queue-Downstream-Lane.md § Known red). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-972.md`:

  **Recommendation.** (a). Drafted wording for §"Known red", replacing its last paragraph: "Until case B is decided, the Linux leg treats exactly one failure as known: case B's `medWrite > PerturbLimitPermille` assertion in `nim-shm-lease`'s observation integration gate. The job passes with that failure alone, and it names the case B record in its summary. Any other failure, including case B failing on another assertion, fails the job. The exception ends when that record closes."

### Q-962 — reprobuild knows its own older hook bodies and migrates them itself (2026-11-30)

- Decision (operator: "Well, why doesn't reprobuild itself gain knowledge of its previous versions, so it can safely migrate older hooks?"): reprobuild records the hook bodies (or contract tokens) of its previous builds and, in
  `ensure`, replaces a managed body it proves older on its own, at shell entry too. A body it cannot prove older
  (unknown, possibly newer) is still refused. The EVM installer's legacy-set proof moves into reprobuild, and the EVM
  installer stops passing `--re-anchor`.
- Applies to: reprobuild-pm `spec/CLI/hooks.md` (`:45` plain `ensure`, `:109` § Re-anchoring Flag, `:510-516` and
  `:628-633` the motivation, `:538-541` the writer-versus-runner guard, which still applies); codetracer-pm
  `spec/Testing/EVM-Portable-Standard-Hooks.md` § "Reprobuild v0.2.35 successor: deliberate re-anchoring" (lines
  185-255: the legacy-set check and the `--re-anchor` call are removed, and the section points to reprobuild's
  migration); the reprobuild hook installer; inbox d044 Q2.
- **For the session:** confirm that the set of known older bodies can be derived from reprobuild's own release
  history (each release's generated bodies and contract tokens), so that the set is produced by the build and not
  maintained by hand.
- Drafted wording, `hooks.md` § `ensure` (after the sentence that `ensure` "never replaces a managed body that
  demands a contract token this build does not generate"):

  > The exception is a body this build knows to be older. Each build carries the set of managed hook bodies, with
  > their contract tokens, that earlier reprobuild releases generated. A managed body that equals one of them was
  > written by an older build, so `ensure` replaces it with this build's body and reports `migrated-older-body`. It
  > does so from any caller, shell entry included. A body in no known set may have been written by a newer build:
  > it is left byte-for-byte and reported `refused-foreign-contract`, as before. The writer-versus-runner guard
  > applies to a migration as to any other replacement.

  and § Re-anchoring Flag, replacing "Never passed by any generated or shell-entry caller.":

  > It replaces bodies whose writer this build cannot identify, so it is a deliberate act: never passed by any
  > generated or shell-entry caller. Bodies of known older builds need no flag; `ensure` migrates them.

### Q-976 — Keyed hash + chain cap (2026-11-30)

- Decision: the live correlation index keeps G6's worst-case insert bound: H1 mixes a random per-member `hash_key` into splitmix64, and an insert that would lengthen a chain past `max_chain` blocks splits that bucket at once, so no insert moves more than `max_chain` blocks (`max_chain` chosen by the benchmark rerun).
- Applies to: `questions/inbox/d050.md` Q2 (ctfs-keyed-families.md §1 G6, §5.3, §5.8.4). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-976.md`:
  - **Drafted wording (option 1),** for §5.3's H1 row: "splits one bucket per insert, and an insert
    that would lengthen a chain past `max_chain` blocks splits that bucket at once; with a
    per-container hash key, no insert moves more than `max_chain` blocks". For §5.8.0 "The hash":
    "H1 mixes the member's 64-bit `hash_key`, drawn at random when the member is created, into
    splitmix64 before taking the bucket." For §5.8.4 Insert, a step 3: "If `b`'s chain would exceed
    `max_chain` blocks, split `b` before appending." `max_chain` is chosen by the benchmark rerun.
  - **Gap plan once answered.** An issue in codetracer-trace-format-spec (public, so citing only
    public documents) for the spec and both writers, held in `ledger-waiting.json` while the bound is
    reached.

### Q-965 — every supported agent is captured; no-capture is diagnostics only (2026-11-30)

- Decision: the second-revision option 1. Every supported agent's LLM traffic is captured; a command no capture route
  wraps is unsupported; `--no-monitoring` (and capture turned off) remain diagnostics modes whose feed shows rows
  without source facts, as FST-B-12 states. No "Show source event" row-menu item is added.
- Applies to: agent-harbor `specs/LLM-Traffic-Sources.md:168-190` (remove the stale amp example, see
  `specs/3rd-Party-Agents/Amp.md:376`; state that a command no capture wraps is unsupported),
  `specs/Design-System/WebUI/activity-feed-gui.md` FST-B-11/12 (unchanged), `specs/AHR-Event-Fusion.md:1626-1640`
  and `:1743-1749` (unchanged), inbox d045 Q2.
- Drafted wording (`LLM-Traffic-Sources.md`, replacing the "a command no capture wraps" case and its amp example):

  > Every supported agent runs with its model traffic captured, through the route its integration names (an
  > environment proxy, the local TLS endpoint, trust injection or the interpose shim). An agent no route can capture
  > is not supported. A session runs uncaptured only by choice, in a diagnostics mode: `--no-monitoring`
  > (`monitoring_disabled`) or capture turned off (`capture_not_requested`); its feed rows carry no source facts
  > (activity-feed-gui.md FST-B-12).

### Q-987 — captcha caps per organization and per user, on one server ledger (2026-11-30)

- Decision (operator: "I think agent harbor should support both per-org caps and per-user caps"): an organization and a user can each set a monthly cap; both are enforced on the server in
  one transactional ledger, so a solve is reserved only when it fits both. **The overcharge response is the
  drafter's proposal** (kept from the recommendation; the operator did not address it): a provider that reports a
  cost above `max-cost-per-solve-minor` is suspended for the rest of the month.
- Applies to: agent-harbor `specs/Browser-Automation/Browser-Command.md` § "Solving a captcha" step 5;
  `specs/Configuration.md` § `[captcha-solver]` (which layers may set which cap); `crates/ah-cli/src/browser_captcha.rs`
  (`SpendLedger`, today a per-daemon file) and a server endpoint; inbox d057 Q1.
- Drafted wording (Browser-Command.md, step 5, replacing the ledger sentence):

  > The check and the reservation are one transaction on the captcha ledger on the server (per provider, currency
  > and month), which every daemon spends through. A solve is reserved only when it fits both the organization's
  > cap and the requesting user's cap, whichever of them are set; a daemon that cannot reach the server refuses
  > (`cap_unavailable`) rather than spend unreserved.

  and after "the cost it reports replaces the reservation" (the drafter's proposal):

  > A reported cost above `max-cost-per-solve-minor` is counted as charged, audited as `captcha_overcharged`, and
  > suspends the provider: every later captcha of the month goes to the person until an administrator re-enables it.

  In `Configuration.md` § `[captcha-solver]`: the organization's layer sets the organization's cap, the user's layer
  the user's cap; each is checked on its own.

- **Widened by the operator, 2026-11-30 (batch 24):** "the caps are not just for capchas. I meant for most kind of
  caps". Every spend or usage cap Agent Harbor offers (model spend, captcha, compute and so on) can be set per
  organization and per user, both enforced on the server, so an action must fit both. The captcha wording above is
  the first instance. The cap specs this applies to (agent-harbor `origin/agents`):
  - `specs/Spend-Circuit-Breakers.md` (model spend caps and their circuit breakers);
  - `specs/Browser-Automation/Browser-Command.md` § "Solving a captcha" (the captcha cap above);
  - `specs/Workspace-Templates.md` (`monthly_spend_cap_usd`, lines 309 and 446);
  - `specs/Fleet-Balance/Compute-Remedies.md` (`monthly-cap` for compute remedies, lines 88 and 190);
  - `specs/Cloud-VM-AWS-Account-Contract.md` (`budget.cap`, today per team, line 197);
  - `specs/Configuration.md` (which configuration layers may set each cap);
  - `specs/Department-SaaS-Connectors.md` (spend capabilities, line 4753) and `specs/REST-Service/API.md` (sessions
    paused on a budget cap, line 3144).
    `specs/Account-Limits-Dashboard.md` shows providers' own usage limits, which Agent Harbor does not set, so it is
    out of scope. The platform specs were not searched here (the platform checkout was not available to this
    session); the follow-up session searches them too. Each cap gains an organization value and a user value, with
    a server-side ledger that reserves against both.

### Q-977 — fine-grained steps are ordinary steps; line or column stepping is a replay policy (2026-11-30)

- Decision (operator: "What is a refinement exactly? I think the recording should have the granual steps. It's a
  movement policy in the replay engine whether step acts as a step over the line or a step within line."): the
  recording stores each fine-grained (column-level) stop as an ordinary step; the separate column-refinement kind
  (`DeltaColumn`, tag 7, "not a logical step") goes. Whether "Next" moves to the next line or to the next stop within
  the line is a movement policy of the replay engine. `logicalStepCount` and step numbering count every fine-grained
  step.
- Applies to: codetracer-trace-format-spec `trace-events.md` § "Encoding Rules" and § "Recorder Integration — Staging
  Values" (the refinement record), the replay engine's stepping specification (the session locates the section that
  defines "Next"), the recorders that emit column stops, inbox d052 Q1. A format change: the session also states how
  traces written with `DeltaColumn` are read.
- Drafted wording (`trace-events.md` § "Encoding Rules", replacing the column-refinement paragraph):

  > Every recorded stop is a step, whether the recorder stops once per line or at several columns of one line. A
  > step is written as `AbsoluteStep` or `DeltaStep` by the rule above; there is no separate column record. The
  > recording does not decide what "Next" means: the replay engine's movement policy chooses whether a step command
  > moves to the next line or to the next stop within the line.

  and in the replay stepping specification:

  > **Movement policy.** "Next" moves by line (to the first step on a different line, or on a later call of the same
  > line) or by stop (to the next step), as the user's stepping mode chooses. Step numbers count every step.

### Q-978 — a writer is dead only when its process is gone (2026-11-30)

- Decision (operator: "The reader should not end up concluding that the writer is dead in this situation. This is
  the bug. We need a smarter protocol for figuring this stuff out."): a reader never declares a writer dead while the
  writer's process exists. Liveness is decided by process identity (pid plus start time, or an OS process handle:
  `pidfd` on Linux, a kqueue `EVFILT_PROC` filter on macOS, a process handle on Windows), never by heartbeat age
  alone; the heartbeat reports only progress. A writer checks its slot before each seal and stops if it was marked
  dead (self-fence), as a defence. **The protocol details need design by the spec owner**, above all the case the
  heartbeat covers today: a writer in another pid namespace whose pid the reader cannot judge.
- Applies to: codetracer-trace-format-spec `ctfs-container.md` § 6 writer liveness, the "Hosted" bullet
  (lines 1318-1325), `codetracer-trace-format-nim`'s heartbeat thread, inbox d052 Q2.
- Drafted wording (the "Hosted" bullet, replacing "The writer is dead when ... or when its heartbeat is older than
  10 seconds ..."):

  > The writer is dead only when its process is gone: a comparable pid and start time no longer name it, or the OS
  > handle the reader holds on it (a `pidfd`, a kqueue process filter, a process handle) reports its exit. A stale
  > heartbeat alone never makes a writer dead; it marks the writer as making no progress. A writer whose process the
  > reader cannot judge (another pid namespace) is not taken over; how such a reader learns of its exit is to be
  > designed. Before each seal a writer reads its own slot and stops if it has been marked dead.

### Q-1203 — hosted CodeTracer sessions: UI heartbeat plus an idle budget (2026-11-30)

- Decision: an open, visible tab with recent user input keeps a hosted CodeTracer session alive; a hidden or idle tab
  suspends it after a configurable idle budget, and the session resumes from the tab.
- Applies to: the hosted CodeTracer session specs (no keep-alive or idle rule exists yet; the session finds the owning
  spec, likely the CodeTracer cloud or collaboration spec, and writes one), the web UI's heartbeat, and billing.
- Drafted wording (for the owning spec, a new "Keep-alive" section):

  > A hosted session stays running while one of its tabs is visible and has had user input within the idle budget
  > (`session.idle-budget`, configurable). The tab sends a heartbeat while it is visible. A session whose tabs are
  > all hidden or idle for longer than the idle budget is suspended, keeping its state; opening or touching its tab
  > resumes it.

- **Narrowed by Q-1344 (2026-12-03):** compute idleness alone drives suspension (the substrate's rule); an open tab
  does not hold compute. The UI heartbeat and the idle budget decide when a suspended session is offered for resume,
  not whether compute stays. The drafted "Keep-alive" wording above is replaced accordingly.

### Q-969 — ReproOS names harness requirements; Agent Harbor implements them (2026-12-01)

- Decision (operator, verbatim in `Q-969.md`; its last sentence: "Agent harbor is the default agentic harness for
  all AI features desribed in the ReproOS specs"): ReproOS specs name only the requirements and contracts an agentic
  harness must meet: what the agent may access, where its model traffic may go, and its sandbox. Agent Harbor is the
  default harness and meets them through its configurable workspaces, its LLM proxy and its sandbox. ReproOS
  components do not implement those duties, so ReproOS gets no host-mediated egress. ReproOS may stay open to other
  harnesses through the same requirements.
- Applies to: reprobuild-pm `spec/ReproOS-Agent-Integration-Protocol.md` (§ Capabilities, § Privacy, the provider
  sandbox at lines 96-103 and 159-160, the local-versus-remote indicator at line 798) and the related ReproOS agent
  specs; the Q-969 record; inbox d046 Q4. The earlier drafted `remix.submit` fix (a plan names the resolved registry
  origin and account, never an alias) is independent of this and still applies.
- **Follow-up work:** audit the ReproOS agent-integration specs for responsibilities that duplicate Agent Harbor's
  (workspace access, model-traffic routing, sandboxing) and rewrite each as a harness requirement that names the
  contract, with Agent Harbor's mechanism cited as the default implementation.
- Drafted wording (a new section in `ReproOS-Agent-Integration-Protocol.md`, before § Capabilities):

  > **The agentic harness.** Every AI feature this specification describes runs inside an agentic harness. Agent
  > Harbor is the default harness. ReproOS states what a harness must guarantee and does not implement it: the agent
  > reads only the files its workspace grants; its model traffic goes only to services the user's policy names and
  > passes through a proxy that enforces that policy; and it runs in a sandbox that denies everything the grants do
  > not name. Agent Harbor meets these through its configurable workspaces, its LLM proxy and its sandbox. Another
  > harness may be used if it meets the same requirements.

### Q-988 — Any exit while incomplete (2026-12-01)

- Decision: the relaunch watchdog restarts an agentic supervisor after any exit while the campaign is incomplete, a clean exit included, up to the bounded number of relaunches (default 3, a proposal); heartbeat-based stall detection is left to a later decision.
- Applies to: `questions/inbox/d057.md` Q2 (specs/CLI/ai-workflow.md; specs/Agentic-Loop-Design-Insights.md; crates/ah-cli/src/implement.rs). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Drafted wording, verbatim from `Q-988.md`:

  **Drafted wording** (new subsection in `specs/Long-Horizon-Task-Execution.md`, linked from ai-workflow.md): "**Relaunch watchdog.** The process that starts an agentic supervisor watches it. When the supervisor exits, cleanly or not, the watchdog asks the campaign-complete probe; if the campaign is not complete it relaunches the supervisor, which resumes from the durable ledger, up to `max_relaunches` times (default 3; 0 disables). A relaunch is recorded in the ledger with the exit status that caused it."

### Q-985 and Q-985a — renames transfer, `moved from` and `@id` trigger real moves (2026-12-01)

- Decision (operator: "Match by target plus terraform-style moved from (that can be used for actual resource moves) sounds reasonable to me, especially if many resources have an efficient move operation that's different from destroy-then-recreate. Having an @id would be another way to trigger these more efficient moves when they are possible."): when a resource's address changes and the old and new addresses name the same
  real-world object, the planner transfers the recorded binding to the new address automatically and reports it as
  moved; nothing is destroyed. A `moved from <old path>` declaration in the source expresses a real move (the object
  changes, for example a file to a new path or a VM to a new host): the planner then uses the resource type's own
  efficient move operation where the type has one, and destroy-then-create only where it has none. A resource whose
  `@id` is kept across the change is matched by it and moved the same way. This applies across the reprobuild DSL,
  not only to home resources.
- Applies to: reprobuild-pm `spec/Configurable-System.md` § 2 "Scope-derived name (default persistence key)" and § 3
  (identity and moves), `spec/Home-Profile-Resource-Lifecycle.md` § "Resource Addresses" (lines 481-493) and §
  "Lifecycle Decision Algorithm", `repro home resource move` (kept as an explicit form), the planner
  (`plan.nim` `composePlan`), the resource-type interface (an optional move operation), inbox d056 Q1. The earlier
  decision recorded in `Q-985.md` (home resources are DSL values with scope-derived identity) stands.
- Drafted wording (`Configurable-System.md` § 3, a new "Moves" subsection; the home spec cites it):

  > **Moves.** A declaration's persistent identity is its scope-derived name (§ 2), or its `@id` when it has one.
  > When a plan finds a recorded identity no longer declared and a declared identity not yet recorded, and both name
  > the same real-world object, it transfers the recorded state to the new identity and reports `moved`; nothing is
  > destroyed. A declaration may state `moved from <old path>` to move a different object: the planner then calls the
  > resource type's move operation when the type provides one (a rename, a migration, a live transfer), and only
  > otherwise plans destroy-then-create, shown as such. An `@id` kept across a change of name or position identifies
  > the same resource and moves it the same way. Two declarations that claim one recorded identity are refused.

### Q-1051 — no launch receipt line; launches open tabs, a multi-agent launch one composite tab (2026-12-01)

- Decision (operator: "I don't think we need this line in the composer at all. Launching sessions creates tabs in the CodeTracer UI. We have composite tabs as well (already designed). This operation will create a composite tab with the 3 sessions as a sub-tabs."): the composer shows no "Started … session …" receipt. Launching opens the session as a
  tab; a launch of several agents opens one composite tab with each session as a sub-tab, per the existing
  composite-tab design. **For the session to resolve:** where an accepted scheduled launch is confirmed, since it
  creates no session yet.
- Applies to: codetracer-pm `design/agent-harbor-front-end/` (`brief.md` views `agent-harbor-composer-launch`,
  `-launch-scheduled`, `-launched`; p2c D9; `inventory.md` INV-P2-10 and INV-X-05), the composite-tab design (the
  session cites it; not located in this pass), nim-agents `Receipt.notice` and `launchLine`, inbox re048 new:1 and
  d061 Q1. The operator's "CodeTracer UI" is this Agent Harbor front end as hosted in CodeTracer.
- Drafted wording (p2c D9, replacing the receipt rule):

  > A launch shows no receipt line in the composer. Each session it creates opens as a tab; a launch that creates
  > several sessions opens one composite tab with each session as a sub-tab, in the answer's order. An answer that
  > names no session yet opens the tab in its waiting state.

### Q-1053 — Name the unread server (2026-12-01)

- Decision: with a fleet server unreadable, the empty-inbox statement names that server as unread instead of claiming nothing is waiting.
- Applies to: Inbox entry `re048/new:3` (`questions/inbox/re048-new.md`), and the batch entries it reconciles: `d061/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1053.md`:
  - **Recommendation.** (a). Drafted wording for `brief.md` `inbox-empty`: "With a server the
    fleet could not read, the notice reads `Nothing known is waiting · <server> could not be
read` and the chrome title `No known input required`." For `control-center-error`: "The
    waiting list stays: it is the inbox's, not the initiatives'."

  ## Sources

  Sources: re048/new:3, d061/Q3
  Origin: spec-review-run-deferred

### Q-1055 — Add `panel` to the gate (2026-12-01)

- Decision: the P3 layout gate also judges the `panel` size, the size these panels dock at.
- Applies to: Inbox entry `re048/new:5` (`questions/inbox/re048-new.md`), and the batch entries it reconciles: `d061/Q5`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1055.md`:
  - **Recommendation.** (a): `panel` is the size these panels dock at. Drafted wording for §11.8:
    "The layout gate judges every P3 story at `panel`, `laptop` and `sidebar`
    (`ctf_layout_judge.sizesOf`)."

### Q-975 (partial) — a missing source is loaded from disk only when its content hash matches (2026-12-01)

- Decided (operator: "Content checksums, but what do you mean that source-level recorders cannot bundle sources? I think they do bundle them"): at capture, the recorder records a content hash (xxh3-128) per source path, as MCR's
  `filemap.bin` already does. When a source is missing from the container, a local file at its path is loaded only
  when its hash matches the recorded one, and it is never written into the container. This closes the case of a
  recipient's own unrelated file (for example `~/.ssh/id_rsa`) being pulled into a foreign trace.
- **Still open (do not act on it):** whether source-level recorders bundle their sources; the operator thinks they do,
  and a fork is checking. Q-975 stays open for it.
- Applies to: codetracer-specs `spec/Testing/UI-CTFS-Schema6-Source-Materialization.md` § Required behavior (the
  import reads a local file only on a hash match, never copies it into the payload), the Schema-6 `paths.dat` (it gains
  a per-path content hash), `MCR-Portable-Trace-Format.md:89` (the existing `content_hash` it follows), inbox d050 Q1.
- Drafted wording (§ Required behavior, replacing the materialization sentence):

  > A trace records a content hash (xxh3-128) for every source path at capture. When the container lacks a source,
  > the viewer may read the file at its original path, and uses it only when its hash equals the recorded one; it
  > never writes that file into the trace payload. A source with no match is shown as unavailable.

### Q-1052 — every host scrolls the control center tab like the web (2026-12-01)

- Decision: the GPUI window and the terminal control-center tab scroll and draw the whole launch form, as the web
  (Electron) tab does, for the near-identical UX across surfaces the operator expects. The fold to a summary line,
  the held overview and the layout judge's two accepted differences for them are retired.
- Applies to: codetracer-pm `design/agent-harbor-front-end/brief.md:1636-1669` (the one-column fold) and `:946`
  (terminal lists already scroll), `p2c-omnibox-and-control-center-study.md` D75 (`:109`) and D84 (reversed; its
  notes 297 and 302), the layout judge's allowances, the GPUI control center (a scroll container) and the TUI tab
  (a scrolling region), inbox re048 new:2 and d061 Q2.
- Drafted wording (`brief.md`, replacing the fold rule at lines 1636-1638):

  > The control center tab scrolls on every host. In one column the launch form is drawn in full under the launch
  > column, and the waiting list and the initiatives follow it below; the tab scrolls to reach them, by keys and
  > mouse wheel in the terminal, as its other lists do. No host folds the form to a summary line.

### Q-1054 — a session's branch decides its grouping (2026-12-01)

- Decision (the operator's words): "A session always works in a particular workspace and a particular branch. The
  session's branch decides. We've moved the sidebar UI to showing "Active branches" for precisely this reason."
- Applies to: codetracer-pm `design/agent-harbor-front-end/brief.md` § "The sessions as tabs, initiatives and
  initiative progress (CTF-P2)", `captures/CTF-P1c/review-5b/findings.md` D1, `initiatives_vm.nim`. They follow
  agent-harbor WHOME-AREQ2 and `specs/Design-System/WebUI/left-sidebar.md` (LSB-6, LSB-23): the sidebar groups
  sessions under Active Branches (workspace plus branch), and the Initiatives membership rule (`planId` against
  `sessionIds`) is retired. The codetracer-pm front-end design has not followed the 2026-11-19 Agent Harbor change
  (9194c5e773); the session brings it in line.

### Q-975 — content checksums guard loading missing sources (2026-12-01)

- Decision: a hash per source path is recorded at capture; replay loads a missing source from a local file only when
  its content matches; nothing loaded for replay is written into the container. Completion before upload is governed
  by codetracer-pm `spec/CLI/ct-mcr/export.md` (with `record.md` and `MCR-Portable-Trace-Format.md`).
- Applies to: codetracer-pm `spec/Testing/UI-CTFS-Schema6-Source-Materialization.md` § Required behavior (its
  "materialize those actual bytes into the trace payload" sentence is wrong under this decision and is replaced),
  schema-6 recorders (add the per-source hash), and `spec/CLI/ct/record.md:556`, whose source-level row lags the
  recorders (JS copies every recorded source into `files/`, Ruby copies the entry program; see Q-975.md).
- Drafted wording (§ Required behavior):

  > A source the trace does not carry is read from its original path only when the file's content hash equals the
  > hash the recorder stored for that path; otherwise it is shown as unavailable. A source read this way serves the
  > replay only and is never written into the trace container.

### Q-989 — imports insert row by row; refused rows are skipped and counted (2026-12-01)

- Decision: the recommended option, after the operator's example and overhead questions. One transaction per import;
  rows inserted one by one; each refused row skipped and counted, so a failed child row never holds back its parent
  table's rows; foreign keys checked immediately; the original database kept in quarantine.
- Applies to: `questions/inbox/d057.md` Q3 (specs/Local-State-Recovery.md § Import; specs/Local-State-Isolation.md DBISO-AREQ17). The drop's text follows verbatim: options with consequences, recommendation and drafted wording.
- Evidence for the session: SQLite backs out only the failing statement under ABORT
  (<https://www.sqlite.org/lang_conflict.html>); a deferred foreign-key violation fails the whole transaction at COMMIT
  (<https://www.sqlite.org/foreignkeys.html#fk_deferred>); measured on m4, row-by-row costs the same as a batch insert
  (0.09 s per 100,000 rows) while a SAVEPOINT per row costs 2.6× (`Q-989.md`).
- Drafted wording (after the "Parents first" bullet, replacing option 2's draft):

  > **Per-row import.** An import runs in one transaction and inserts each table's rows one by one, parents first. A
  > row the target refuses (a constraint, a type, a missing parent) is skipped and counted in the import report by
  > table and reason; it never rolls back other rows. Foreign keys are checked as each row is inserted, never
  > deferred to COMMIT. The source database is kept unchanged in quarantine.

### Q-1057 — a typed sudo password is cleared when sent (2026-12-01)

- Decision: a typed sudo password is held only until the action it was typed for has been sent, then cleared.
- Applies to: Inbox entry `re048/new:7` (`questions/inbox/re048-new.md`), and the batch entries it reconciles: `d061/Q7`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1057.md`:
  - **Recommendation.** (a). Drafted D18 wording: "A sudo password is held only until the action
    that carries it is sent, and is cleared then, and when the page is left, reset or disposed; a
    failed action asks for it again. It is never recorded, logged or kept after that."

### Q-1058 — DeepReview becomes offering C8, following codetracer.com (2026-12-01)

- Decision (operator, verbatim in `Q-1058.md` and in § Standing rules): DeepReview is added as offering C8 with its
  page, pricing, gates and rollout phase. Its wording follows how codetracer.com presents DeepReview today where the
  site covers it; where the live site and the specs differ, the difference is recorded (§ Standing rules).
- Applies to: codetracer-pm `Marketing/Offering-Map.md` §3 (C1-C7 gain C8), `Website-IA.md` (its page),
  `Rollout-Roadmap.md` (its phase), the pricing spec, `Marketing/Home-Copy.md` (the bullet stays, aligned with the
  site), the record
  `issues/2026-11-30-the-home-page-sells-deepreview-while-the-offering-map-site-map-and-rollout-name-no-deepreview-offering.md`,
  inbox re048 new:8 and d061 Q8. The session first reads codetracer.com's DeepReview text and records how it differs
  from the specs. The rejected draft ("DeepReview _(coming)_") is not applied.
- **Correction, 2026-12-01 (batch 29):** the operator added "Deep Review is a CodeTracer feature btw, now Agent Harbor's feature". DeepReview is a **CodeTracer** offering, not an Agent
  Harbor one: C8 in CodeTracer's offering map, page and rollout (all in codetracer-pm, as listed above), following
  codetracer.com's presentation. The reading of "now" as "not" is the broker's interpretation, which fits the
  CodeTracer offering map and codetracer.com, pending the operator's confirmation. Nothing about DeepReview goes into
  Agent Harbor's specs or site.

### Q-1060 — a budget pause releases automatically once no cap blocks (2026-12-01)

- Decision: option (c), not the recommendation. The server re-evaluates `paused_by_budget` sessions when a window
  rolls over or the policy changes, and resumes each session that no current cap blocks; no approval is needed. An
  approval (a top-up) is still how a session resumes while a cap does block it.
- Applies to: Inbox entry `re049/new:1` (`questions/inbox/re049-new.md`), and the batch entries it reconciles: `d063/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. The Spend-Circuit-Breakers milestone (M5) gets the re-evaluation and the event; its verification
  entry: "a session paused by a daily cap resumes by itself after the UTC day rolls over, and no override row exists".
- Drafted wording (replaces the round D2 paragraph of `specs/Spend-Circuit-Breakers.md`):

  > A `paused_by_budget` session resumes by itself once no cap blocks it. The server re-evaluates every paused
  > session's current caps, in the window instances of now, when a window it was paused by rolls over and when the
  > policy changes; a session that no cap blocks has its budget hold cleared with a `budget_constraint_expired`
  > record and no override row, and resumes. While a cap still blocks, a message, a Manager decision and a plain
  > `POST /sessions/{id}/resume` are refused with `409 session_paused_by_budget`, and only an approval resumes it.

  and round C step 2 drops its fallback: "When the policy no longer caps the window in the tripped unit, the session
  is released automatically, as above."

### Q-1062 — Hosted runs the SSR build (2026-12-01)

- Decision: the hosted Admin Console runs the server-rendered (SSR) build, so it works without JavaScript, with progressive enhancement.
- Applies to: Inbox entry `re049/new:3` (`questions/inbox/re049-new.md`), and the batch entries it reconciles: `d064/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1062.md`:

  **Drafted wording (option 1).** Topology § 2 row 5: "**WebUI** | The logged-in product UI, server-rendered with progressive enhancement (the SolidStart server build). It renders every route's initial data and handles the no-JavaScript `POST` fallbacks and step-up challenge pages of `Enterprise-Admin-Console.md` § 8.4, and proxies `/api/v1/*` to the access-point. Two delivery options — pick one, see § 4 + § 6." § 4 Option A: "the access-point runs the WebUI server build as a sidecar unit"; Option B: "Cloudflare Pages with Functions (the SolidStart `cloudflare-pages` preset)". § 1: "The marketing site is a static deployment on Cloudflare Pages; the WebUI runs on Pages Functions or beside the access-point."

### Q-1063 — Admission caps (2026-12-01)

- Decision: paid tiers get admission caps that admit no new metered compute or tokens once reached; per Q-987, the caps can be set per organization and per user.
- Applies to: Inbox entry `re049/new:4` (`questions/inbox/re049-new.md`), and the batch entries it reconciles: `d064/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1063.md`:

  **Drafted wording (option 1).** Pager C bullet: "**Budget caps that stop new spend:** per-team and per-campaign caps admit no new metered compute or tokens once reached; a turn already running finishes, so spend can pass a cap by at most the work in flight. Seats and snapshot storage are billed as usual. Executors auto-stop after 30 idle minutes; every rate is on one published price book — the bill is reconstructible from the usage ledger, line by line." `Platform-Commercial.md`, new subsection under the metering section: "Customer spend caps (paid tiers): an `owner` or `billing_admin` sets a cap per organization, team or campaign and billing period over the compute and token meters. Admission reserves against every enclosing cap before a turn or an executor start (the Free-tier reserve-before-consume rule); a reservation that would exceed any cap is refused with `402 spend_cap_reached`. Admitted work finishes. Seat fees and storage are not capped."

### Q-1064 — Per tenant on first use (2026-12-01)

- Decision: the org-switch token epoch is kept per tenant, created on first use; the identity-level fast-reject stays as the guard against stale sessions.
- Applies to: Inbox entry `re049/new:5` (`questions/inbox/re049-new.md`), and the batch entries it reconciles: `d064/Q4`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1064.md`:

  **Drafted wording (option 1)**, replacing the cache sentence of § 1.2: "For a human token the `token_epoch` passed in is the per-`(tenant, principal)` epoch of the session's binding for the resolved tenant. The session-validity cache holds one binding per `(principal_id, session_id, tenant_id)`: it is created the first time the session acts in that tenant, from the then-current `principal_entitlement.access_epoch`, and only for a session that passed the identity-level fast-reject; it is never rewritten. A bump of that tenant's epoch therefore fails the session there until it refreshes, while its bindings in other tenants stand." Plus an ECP M2 test: "a member of A and B switches to B, is removed from B, and is denied in B while still allowed in A; a session minted before a removal from B never binds B".

### Q-1065 — every resource has an explicit owner: a team or the creator's personal profile (2026-12-01)

- Decision (operator: "I think we want a model that's similar to Github. You always pick where resources go, but you can place them in your personal profile"): like GitHub's organization and personal accounts, every session, workspace, repository
  and draft has an owner chosen at creation, either a team or the creator's personal profile. There is no team-less
  organization resource, so the three readings of `team_id IS NULL` collapse into one model. A personal-profile
  resource is visible to its owner, plus the operator access the platform's support rules allow; today's rule that
  organization operators reach it is kept, **for the session to confirm** against the support rules.
- Applies to: agent-harbor `specs/Organizations-and-Teams.md` § "Resource scoping and dashboards" (the
  `OR team_id IS NULL` predicate), § "Identity and Active Team" (the operators-only rule), § "Membership and Access"
  (the personal-workspace reading of the viewer gate), `specs/REST-Service/API.md` § Drafts, `specs/Fleet-Monitoring.md`,
  the direct-route code (`with_org_level_access`), the creation paths (each asks where the resource goes), and
  Inbox entry `re049/new:6` (`questions/inbox/re049-new.md`), and the batch entries it reconciles: `d064/Q5`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.. Q-214 (an imported session's team, handed over to the Fleet-Session-Archive plan) is decided by the same
  model: an imported session is placed in a team or the importer's personal profile.
- **Migration:** existing rows with `team_id IS NULL` move to their creator's personal profile (`owner_user_id`);
  a row with no recorded creator is listed for an organization owner to place.
- Drafted wording (`Organizations-and-Teams.md` § "Resource scoping and dashboards", replacing the predicate
  paragraph; the other two sections point to it):

  > **Ownership.** Every resource is owned either by a team or by one member's personal profile, chosen when it is
  > created; a creation that names neither is refused. A team-owned resource is reached through team membership, as
  > described above. A personal-profile resource is visible to its owner only, and to organization operators under
  > the support rules (§ Identity and Active Team); other members reach it only through
  > a share. Lists filter on `owner_team_id = ? OR owner_user_id = ?` for the caller's active team and the caller.

### Q-1066 — SP honours remitted terms (2026-12-01)

- Decision: at a Partner's exit, Schelling Point honours the terms resold customers have already paid (remitted) for, until their migration or at the latest the Day-90 sunset, with the cost set off against the exiting Partner.
- Applies to: Inbox entry `re049/new:7` (`questions/inbox/re049-new.md`), and the batch entries it reconciles: `d064/Q6`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1066.md`:

  **Drafted wording (option 1)**, new paragraph in program § 11 and PA § 14.7(d): "Resold customers. When a Resold customer migrates, and at the latest at the Day-90 sunset, billing for the AH portion moves to Schelling Point. AH entitlements whose wholesale price Partner has remitted continue to the end of their paid term without further charge and then renew at Schelling Point's standalone price; wholesale amounts Partner has not remitted remain due and are set off against Partner's final Commission Statement. Partner's administrative access to a migrated customer's organization ends at migration; the organization, its members and its data are kept. Referred customers are billed by Schelling Point throughout and are not affected."

### Q-1067 — Tab manifest on reload (2026-12-01)

- Decision: a page reload sends a manifest of the open tabs, so a reload with several tabs restores all of them.
- Applies to: Inbox entry `re049/new:8` (`questions/inbox/re049-new.md`), and the batch entries it reconciles: `d065/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1067.md`:

  **Drafted wording for (b)** (D2, replacing the _page reloads_ and _what a reload is sent_ bullets):

  > - _The page reloads._ A page keeps its tab manifest (each tab's session id and recording, in tab
  >   order) in `sessionStorage` and presents it in the handshake with its new document id. The
  >   server resumes every listed session that is still the client's and releases the client's
  >   sessions the manifest does not list. A handshake with no manifest is treated as a manifest of
  >   the first tab.
  > - _What a reload is sent._ Each resumed tab's selection and last position. A tab's messages are
  >   kept for its next socket while its session is kept.

### Q-1068 — Fail input-only; raise budgets (2026-12-01)

- Decision: a workflow run stuck on an input-only blocker fails instead of waiting forever, and its budgets can be raised to let it continue.
- Applies to: Inbox entry `re049/new:9` (`questions/inbox/re049-new.md`), and the batch entries it reconciles: `d066/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1068.md`:

  **Drafted wording for (a)**, to replace the last sentence of the GW4 bullet in § Lowering and durable execution and to add one sentence to § Workflow runs:

  > An unknown test, `until`, item list, carried value, deadline, correlation or input never selects the false branch. While any operand can still change (a deadline or correlation still to arrive, an operation not yet settled), it blocks (`condition_unknown`). When every operand is the run's input or a settled result, it never can, and the run settles `failed` with that `condition_unknown` as its error, keeping its operations' receipts.
  >
  > `POST /{runId}/budget` (`If-Match` its ETag; `{manager, supervisor}`) raises a frozen run's `maxDurationSeconds` or `maxCostTokens`, within every ancestor's budget, and the run resumes. A run that is `blocked` is otherwise left by `cancel`.

  **Gap record once answered:** a GW milestone deliverable (GW4 follow-up or GW11) and a run-layer test in `crates/ah-rest-server/src/workflow_run_tests.rs`. The test runs a definition whose router tests an absent optional input field after an operation node has succeeded. Under (a) it expects `failed`; today it gets `blocked`. The control is the same definition with the field present.

### Q-1069 — Billing doesn't count (2026-12-01)

- Decision: Schelling Point's checkout and invoicing alone do not count as AH Infrastructure, so hosted billing does not by itself put a SKU in the 20% tier.
- Applies to: Inbox entry `re050/new:1` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d067/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1069.md`:
  - **Drafted wording (a).** Program § 3, Managed-Infrastructure row: "The Bundled Offering relies,
    in whole or in part, on AH Infrastructure that serves the end customer (e.g., the hosted control
    plane, Managed Executors). Schelling Point's checkout, invoicing and collection under the
    Referred sub-model (§7.1) do not count. Schedule B §2 is the operative test." Schedule B § 2
    and PA § 3.2 drop "hosted billing" and gain the same sentence about commerce-only services; PA
    § 3.2 points to Schedule B § 2 instead of restating the test.

### Q-1070 — Declare included quantity (2026-12-01)

- Decision: a metered capability inside a flat-priced bundle declares its included quantity, and overage is charged at no less than the Schedule A rate, so the floor stays checkable.
- Applies to: Inbox entry `re050/new:2` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d067/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1070.md`:
  - **Drafted wording (a)**, after the "same unit and service period" sentence of program § 6.2 and
    PA § 5.2: "A Bundled Offering that includes a usage-metered AH Capability states the quantity
    included in its price, and bills usage beyond it at no less than the Schedule A rate. For the
    floor, `StandalonePrice_AH(c)` of such a Capability is its Schedule A price for the included
    quantity."

### Q-1071 — the floor follows the current Schedule A, after advance notice to Partners (2026-12-01)

- Decision (operator: "I think we must enforce the rule that a partner cannot undercut SPL, but sufficient notices should be given to the partners for this type of changes"): the absolute pricing floor (Q-992) is enforced against the Schedule A in force; a
  Schedule A price change takes effect for Partners only after an advance notice period, so a Partner can reprice
  its bundles before the new floor binds. **The period is the drafter's proposal: 60 days.**
- **Open, not decided (for the spec owner):** whether an end customer's already-committed fixed term keeps the price
  it was sold at. The operator did not address it; the session must not decide it, and records it as an open
  question in program § 6.3.
- Applies to: Inbox entry `re050/new:3` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d067/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording (program § 6.3 and PA § 5.3, replacing the recommendation's draft):

  > Schelling Point gives Partners written notice of a Schedule A price change at least 60 days before it takes
  > effect. From its effective date the pricing floor (§ 5.2, absolute) is checked against the changed Schedule A,
  > for new orders and renewals alike; a Partner reprices its bundles within the notice period. _Open: whether a
  > fixed-term commitment ordered before the effective date keeps its price until the end of its term._

### Q-1072 — each content item's training regime follows the SKU that served it (2026-12-01)

- Decision: option 2, not the recommendation. Every operation records the SKU it ran under, and that SKU's training
  regime governs the content it produced, so a workspace served by several SKUs carries content under different
  regimes. A white-labeled customer's opt-out reaches Schelling Point through the Partner, which relays it.
- Applies to: Inbox entry `re050/new:4` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d067/Q4`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. Needs per-operation SKU attribution in the data pipeline (a gap record or milestone).
- Drafted wording (program § 13.4 first bullet and Schedule L § 4.1):

  > Each operation records the SKU it ran under, and the training regime of that SKU governs the content the
  > operation handled. A workspace served by several SKUs therefore holds content under several regimes; no SKU's
  > regime extends to content another SKU handled. An end customer's opt-out applies to every SKU serving the
  > workspace. A White-Labeled Offering's end customer opts out through the Partner, which relays the opt-out to
  > Schelling Point within the period Schedule L sets.

### Q-1074 — Keep additive; note residual (2026-12-01)

- Decision: the store keeps the `prefix_references` change additive and does not bump `user_version`; the residual (an older build's GC may reap prefixes held only through `prefix_references`) is stated, and the bump is folded into the next incompatible schema change.
- Applies to: Inbox entry `re050/new:6` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d068/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1074.md`:

  **Recommendation.** (a) now, with (b) folded into the next incompatible schema change rather than spent on this one; the window closes as old binaries age out. Drafted wording for §"Schema changes", after the **Additive** item: "A table that adds liveness (it makes a prefix live that the older collector would collect) is additive only for reading. Until every build that may collect the store reads it, an older collector can reap what it protects; the next incompatible change bumps the version so that this window closes."

### Q-1075 — One rule for every restore (2026-12-01)

- Decision: a record with undeclared products is never restored, whatever the storage mode; peer publishing does not waive the S7 completeness gate for in-place restores.
- Applies to: Inbox entry `re050/new:7` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d068/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1075.md`:

  **Recommendation.** (a): restoration is where an incomplete tree appears, and the storage mode is not evidence of completeness. Drafted wording to replace the rider's second sentence: "The S7 completeness gate applies to every restore, whatever stored the payloads: a record whose action left undeclared products is reused in place only while its outputs are present, and is never restored." Incremental-Invalidation Step 3.3's open bullet then points here.

### Q-1076 — Public-only, like Nix (2026-12-01)

- Decision: the system shared store is public-only, as Nix's store is: private realizations go to the per-user store, and queries are scoped to the caller.
- Applies to: Inbox entry `re050/new:8` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d068/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1076.md`:

  **Recommendation.** (a): it keeps the store's sharing model simple and matches the 0755/0644 modes already specified. Drafted wording, a new first paragraph of §"ACL And Permission Model": "A system shared store holds only artifacts that every user of the host may read. A realization whose inputs any user may not read (a private source, a credentialed fetch) is refused by the system daemon and realized in the caller's per-user store. `QueryRoots` and `Status` return the caller's own rows, and every user's only to a member of the store's administrators group."

### Q-1077 — Split, as built (2026-12-01)

- Decision: M70 has two parts, as built and run: a sandboxed gate, and a separate real-host qualification that the user starts; the isolation rule keeps no exceptions.
- Applies to: Inbox entry `re050/new:9` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d068/Q4`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1077.md`:

  **Recommendation.** (a): it matches what was built and run, and keeps the isolation rule without exceptions. Drafted §"Purpose" second paragraph: "M70 has two parts. The **gate** runs the whole profile against a fixture home and the `HKCU\Software\Reprobuild-Tests` subkey, under the suite's isolation rules (Test-Suite-Architecture-Guidelines §"Tests Do Not Change the Invoking User's Home"), and runs in every suite. The **real-host qualification** applies the same profile to the user's own host and `~/dotfiles`; it runs only when the user starts it, is never discovered by a suite run, and begins with the recovery proof of §"Pre-Flight"."

### Q-1079 — Bump at next full re-run (2026-12-01)

- Decision: `chain-snapshot@3`, which requires the six facts, is introduced at the next full producer re-run, replacing the in-place `@1`/`@2` exception.
- Applies to: Inbox entry `re050/new:11` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d069/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1079.md`:

  **Drafted wording (option 1), replacing the exception in §5.2a:**

  > The six facts of §5.3 are required from `blocktracer/chain-snapshot@3` on. A reader
  > accepts `@1` and `@2` without them and refuses a `@3` that lacks one, naming the member
  > and this rule.

  The gap plan would be a deliverable in `Chain-Producer-Contract.milestones.org`, attached to
  the next full producer re-run. No issue is needed: the decision is already recorded as open
  in the document.

### Q-1080 — Format + generation + pointer (2026-12-01)

- Decision: search index paths separate the format from the rebuild generation, `/idx/hash/{format}/{gen}/{prefix}.bin`, with a short-lived `current.json` pointer, and the same layout for names.
- Applies to: Inbox entry `re050/new:12` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d069/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1080.md`:

  **Drafted wording, Search-And-Routing §5:**

  > ```
  > /idx/hash/current.json                    the generation and the formats it is published in
  > /idx/hash/{format}/{gen}/{prefix}.bin
  > ```
  >
  > A rebuild publishes a new `{gen}` and then moves `current.json`. A shard URL is never
  > rewritten. `{format}` changes only when the stored bytes change shape (§5.5).

  The same layout would go in §6 for names, in the Static-Site-Architecture §2.9 registry
  rows (`/idx/*/current.json` mutable, 0 s / s-maxage 5 + SWR), and in Publishing-And-Caching
  §4.

### Q-1073 — DPA; new provider off (2026-12-01)

- Decision: the DPA's objection timeline governs a new LLM sub-processor, and a new provider serves no existing SKU configuration until the Partner enables it.
- Applies to: Inbox entry `re050/new:5` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d067/Q5`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1073.md`:
  - **Drafted wording (a)**, program § 13.4 sub-processor bullet: "Changes to this list follow the
    DPA (§6.4 notice, §6.5 objection). A newly added LLM sub-processor receives no content of an
    existing SKU until the Partner enables it for that SKU (Schedule L §7.2)." PA § 13.4 says the
    same and drops its own objection timing. Schedule L § 7.2 gains: "A provider added to Schedule D
    after a SKU's configuration is disabled for that SKU until the Partner enables it."

### Q-1083 — State only (2026-12-01)

- Decision: the anonymous job `GET` returns only the coarse public state, with no time; `acceptedAt` is returned only in the `POST` response.
- Applies to: Inbox entry `re050/new:15` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d069/Q6`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1083.md`:

  **Drafted wording (option 1), §5.3.2 response table:**

  > | `acceptedAt` | Returned to the requester by `POST` only; the anonymous `GET` omits it (Threat-Model BT-25) |

  This finding is waiting in the ledger (F13).

### Q-1082 — block suggestions check coverage; name search gets edge-prefix postings (2026-12-01)

- Decision: options a1 and b2. Block suggestions offer only blocks inside a published coverage window, read from the
  coverage metadata the client already holds; name search gets edge-prefix postings so as-you-type autocomplete
  works. The operator asked whether the spec already defined prefix postings; it does not (§ 5.0a covers hash
  prefixes only), so the decision adds them, with `minPrefix` 2 and `prefixTopN` 20 published in `meta.json`.
- Applies to: codetracer-pm `Search-And-Routing.md` § 3 (block suggestions), § 6 (after the shard layout), § 7 and § 8
  (`prefixName` and `exactName` scores), Page-Descriptions § 9 and § 11, inbox re050 new:14 and d069 Q5.
- Drafted wording (`Search-And-Routing.md` § 6, from the "Wording for the decision" section of `Q-1082.md`):

  > **Prefix postings.** At build time each normalised term also contributes postings under every prefix of it from
  > `minPrefix` characters (default 2, published in `meta.json`) up to the full term. A prefix's key is hashed and
  > sharded exactly like a term, so a query for a typed fragment fetches the one shard its fragment hashes to. Each prefix
  > keeps only its `prefixTopN` highest-weight postings (default 20, in `meta.json`), with curated labels outranking
  > self-declared names (§ 6.2), so short prefixes stay bounded. A prefix posting is marked as such, and § 8's
  > `prefixName` score applies to it; an exact term posting scores `exactName`. A fragment shorter than `minPrefix`
  > fetches nothing and is shown as not attempted (§ 7, Page-Descriptions § 11's fourth outcome).

  Prior art: edge n-gram indexing
  (<https://www.elastic.co/guide/en/elasticsearch/reference/current/analysis-edgengram-tokenizer.html>).

### Q-1078 — a truncated comparison says what it saw; the user can ask for the full one (2026-12-01)

- Decision (operator: "OK, but why are we comparing only a prefix here? I think these UI decisions are not particular ly hard. The UI must be honest (it should state what is known - there is a match up to a certain bytes). If the limits are safety measures and a way to produce an useful result faster, the user should be given the option to invoke the full comparison by paying the price for waiting the result."): a project-definition module's "equal" over truncated input is shown as "equal over the
  first N bytes", never as "equal"; a "different" found inside the prefix is shown as "different". The scratchpad
  offers "compare in full", which runs the module on the whole values, with the wait shown.
- Why only a prefix (the operator's question): `MaxExecutableInputBytes` (4096 bytes) and the depth bound 8 are a
  sandbox safety and latency cap on the tree the host encodes into the module's memory (§ 7.1). The full comparison
  lifts that cap at the user's request; whether a hard ceiling remains (memory, time) is for the session to state.
- Applies to: codetracer-pm `spec/Architecture/Project-Definitions.md` § 7 and § 7.1 (and § 8, which gains the case),
  codetracer `value_comparison.compareWithDefinition` (today it maps a truncated `0` to `cvEqual`), and the inbox
  entries named in `Q-1078.md`.
- Drafted wording (§ 7.1, after the truncation sentence):

  > When the host truncated either value, a module's `0` means "equal over what was passed": the scratchpad shows
  > "equal over the first N bytes", never "equal", and a non-zero result is shown as "different". The scratchpad then
  > offers "Compare in full", which encodes both whole values, lifting `MaxExecutableInputBytes` and the depth bound
  > for that one call, and shows the comparison as running until the module answers. A hard ceiling on memory and run
  > time still applies to the full call; a value beyond it is reported as too large to compare in full.

### Q-1084 — `--range` counts positions in the file by default; a flag selects GEIDs (2026-12-01)

- Decision (operator: "Both can be supported. I think position in file makes more sense as a default because it's going to be faster and these are tools for dumping data primarily"): `--range S:E` selects by position in the file by default, the fastest form for a dumping
  tool; a flag switches it to GEIDs, with threads merged by the recorded synchronization edges, then by GEID.
  **The flag name `--range-by geid` (values `position`, the default, and `geid`) is the drafter's proposal.**
- Applies to: codetracer-pm `spec/CLI/ct-mcr/trace/events.md` High-Level Rules and Options, codetracer-native-recorder
  `ct_cli/src/ct_cli/trace_cmd.nim` `runTraceEvents` (which must state its position order), inbox re050 new:16 and
  d069 Q7.
- Drafted wording (events.md High-Level Rules and the Options table):

  > **What `--range` counts.** By default `--range S:E` selects events by their position in the trace file: the
  > order in which the file stores them, thread by thread, before any `--thread` filter. With `--range-by geid` it
  > selects the events whose GEID is in `[S, E)`, merging threads by the recorded synchronization order and ordering
  > events that no synchronization orders by GEID; every printed line then carries its GEID.

  and a new Options row: `--range-by <position|geid>`, environment `CT_RANGE_BY`, default `position`, "What `--range`
  counts".

### Q-1086 — Refuse rr/mcr/ttd (2026-12-01)

- Decision: a language with a dedicated recorder takes `db` or `materialized` as its backend; `ct record --backend rr|mcr|ttd` is refused for such a target.
- Applies to: Inbox entry `re050/new:18` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d070/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1086.md`:

  **Drafted wording for option 1** (replacing the ⚠ paragraph in Backend Selection): "**A language with a dedicated recorder takes `db` or `materialized`, and nothing else.** Both name that language's own recorder, which is what the desktop welcome screen sends. A native value (`rr`, `mcr`, `ttd`) names a mechanism that recorder does not have, and is refused by name, as on the native path." The code change goes to a new issue record or to the Native-Target-Recognition milestones file.

### Q-1087 — One rule in §3.14 (2026-12-01)

- Decision: Build-Output-Pane §3.14 owns the rule for which file declares build tasks; Edit-Mode-Toolbar §3.1 and §3.2 point to it.
- Applies to: Inbox entry `re050/new:19` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d070/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1087.md`:

  **Recommendation.** Option 3 states one rule in one place and strands nothing: Build-Output-Pane §3.14 owns the task sources; Edit-Mode-Toolbar §3.1/§3.2 points to it. Drafted wording for §3.14: "The task list lives in the PROJECT: a `tasks.json` (`.vscode/tasks.json`, then a root `tasks.json`) task with `group.kind == "build"` and `package.json` `scripts.build` first, then `.codetracer/build.yaml` under the folder Edit mode opened; with none of them there is no task, and the picker says how to add one." `NoBuildTasksText` then names `tasks.json` first. The finding as written (that the message misleads users today) does not hold: the message matches the reader in use.

### Q-1081 — warming starts after the first input on indexable pages (2026-12-01)

- Decision (operator: "After first input sounds good. Our debugger core is also designed to be high cachable, so I hope this is implemened properly. It's supposed to be downloaded only once per version per computer IIRC"): on an indexable transaction page, warming starts after the user's first input, so the
  SEO rule governs.
- **Check item for the session:** confirm that `Rendering-And-Delivery.md` states that the debugger core (its JS
  bundle and the replay WASM) is content-addressed per version and served as immutable (versioned paths,
  `Cache-Control: public, max-age=31536000, immutable`), so a browser downloads it once per version; and confirm that
  the built site does so (inspect the response headers and asset paths). If the spec does not say it, add this
  sentence to § 3.3 with the drafted row below: "The debugger core (bundle and replay WASM) is served from versioned,
  content-addressed paths as immutable, so a browser downloads each version once." If the site does not do it,
  record an issue.
- Applies to: Inbox entry `re050/new:13` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d069/Q4`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1081.md`:

  **Drafted wording, Rendering-And-Delivery §3.3, a row above "Transaction page":**

  > | Indexable entity page (I0–I2, SEO §5) | **No warming at idle.** Pointer over or focus on the Debug action starts the same warming the page's class would get; nothing heavy loads before it (SEO §10.3) |

  The other half of F12 (the sitemap rule of SEO §13) was a wording defect. It is corrected in
  `045cc8fc`.

### Q-1088 — Entry point decides (2026-12-01)

- Decision: in a native binary with components in more than one language, `primary` is the language of the compilation unit holding the entry point; confidence keeps grading presence.
- Applies to: Inbox entry `re050/new:20` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d070/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1088.md`:

  **Drafted wording for option 1** (new paragraph after C1 in §5.3): "**C1n — in a native binary, the entry point names the primary.** When the binary's bytes yield claims for more than one language, `primary` is the language of the compilation unit that defines the entry point, if the debug information names it; the other languages stay in `components[]`. Without that information C1 applies." The recognizer change goes to the NTR-3 milestone as an item.

### Q-1090 — Separate bundle path (2026-12-01)

- Decision: a Noir Studio snapshot's page stays `/s/<id>`, and its immutable bytes are served from a separate path, `/s/<sourceBundleId>/bundle`.
- Applies to: Inbox entry `re050/new:22` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d070/Q5`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1090.md`:

  **Drafted wording for option 1.** §1b.0 Snapshot row, last column: "Opens the application, which reads one immutable static file, `/s/<sourceBundleId>/bundle`". §1b.1 line: "`/s/<sourceBundleId>/bundle` the immutable bundle it names". §1b.4 cache table: "| `/s/*/bundle` | **Immutable** | `public, max-age=31536000, immutable` |", and the entry document row covers `/s/<id>` itself. The code change goes to an issue record once decided.

### Q-1089 — `paths.dat` records state their kind and lengths explicitly (2026-12-01)

- Decision: each interning record says whether it is qualified or bare and carries explicit lengths, so a path that
  contains byte 0x1f (which POSIX allows) reads back unchanged; no reader splits a record at 0x1f.
- Applies to: Inbox entry `re050/new:21` (`questions/inbox/re050-new.md`), and the batch entries it reconciles: `d070/Q4`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. The drafted wording is in that record's "Decision needed" section; the session applies the
  explicit-kind option from it and updates the Nim reader.

### Q-1091 — Hard round/cost cap (2026-12-01)

- Decision: the agentic design campaign keeps its stall rule as the normal end, and a hard cap on review rounds and cost (`--max-rounds`) ends a concept whose reviewer never converges.
- Applies to: Inbox entry `re051/new:1` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d071/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1091.md`:

  **Drafted wording** (`ah-lib/workflows/design/campaign.md`, after the paragraph quoted above): "Each concept gets at most {{MAX_ROUNDS}} review rounds (`--max-rounds`). A concept that reaches it is presented as it stands, with the reviewer's open notes." Code: `design.ts` passes `MAX_ROUNDS` into the template.

### Q-1092 — Moderate (2026-12-01)

- Decision: when no operator-latency samples exist, the Manager uses the Moderate autonomy class.
- Applies to: Inbox entry `re051/new:2` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d071/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1092.md`:

  **Drafted wording** (`default-autonomy.md` § 1, after the class list): "When the latency is `(not measured)` (no answered request in the sample window), use **Moderate**."

### Q-1094 — Notify; verification pending (2026-12-01)

- Decision: reopening a milestone notifies the milestones admitted on its completion, which keep running, and returns the reopened milestone's own verification entries to `pending`.
- Applies to: Inbox entry `re051/new:4` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d071/Q4`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1094.md`:

  **Drafted wording** (`Task-Details-Review-Sidebar.md` § Reopen Milestone, appended): "Its `*** Verification` entries return to `status: pending`. Milestones admitted on its completion keep running; the reopen notice names them to their campaigns."

### Q-1093 — `:external_prereqs:` gates admission (2026-12-01)

- Decision: option 1, not the recommendation. A milestone is admitted only when every entry of its
  `:external_prereqs:` is `completed` or `done`, as the property table already says. The scheduler resolves each
  `<file>#<ID>` reference into the other plan file and checks its status; `ah milestone check` reports an unresolvable
  or unfinished external prerequisite as blocking.
- Applies to: Inbox entry `re051/new:3` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d071/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. The scheduler (reading other plan files is not established today) and `ah milestone check` change;
  FM9 in `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org` is held back until
  `Task-Details-Review-Sidebar.milestones.org#RS2` is green, and that plan's statement that `:depends_on:` alone is
  authoritative changes.
- Drafted wording (`ah-lib/specs/Milestones-Files.md` § Dependency gating, replacing its first two sentences):

  > Dependency gating uses the extracted list, `:depends_on:` and `:external_prereqs:`. A milestone can start only
  > when every dependency that names another extracted milestone is `completed` or `done`, and every
  > `:external_prereqs:` entry (`<file>#<ID>`, resolved relative to the repository) names a milestone whose status is
  > `completed` or `done`. An entry that does not resolve blocks admission and is reported by `ah milestone check`.

### Q-1300 — ReproOS v1 is the desktop; the other capabilities follow in order (2026-12-01)

- Decision: the recommended option. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: reprobuild-pm ReproOS vision and the new ReproOS specs (see `Q-1300.md`). Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording, verbatim from `Q-1300.md`:

  **Drafted wording for option 1**, replacing the vision's mobile bullet:

  > - The Android-based ReproOS phone (`ReproOS-Mobile.md`) and
  >   managing existing Android and iOS phones from the desktop
  >   (`ReproOS-Mobile-Catalog.md`). v1 is desktop +
  >   workstation; the Android catalog and stock-Android management are the first mobile
  >   step after it, the native phone follows, and iOS device management after that.
  > - Hardened mode (`ReproOS-Hardened-Mode.md`) and personal
  >   cloud services (`ReproOS-Personal-Cloud.md`) are
  >   post-v1; the installer offers hardened mode only once it has passed its adversarial audit.

### Q-1301 — the ReproOS phone is built on plain AOSP by ReproOS (2026-12-01)

- Decision: option 1, not the recommendation. ReproOS builds plain AOSP itself, with its own keys, for maximum
  independence. It takes on device trees, security-patch integration and all hardening, since Google no longer
  maintains Pixel device trees in AOSP. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: reprobuild-pm `spec/ReproOS-Mobile.md` § "Platform" → "The Android base" and "Supported devices";
  `milestones/ReproOS-Mobile.milestones.org` ROSMOB-M0 and ROSMOB-M1. Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording (replacing the decision block):

  > The platform is built by ReproOS from plain AOSP, reproducibly and with ReproOS's own keys. ReproOS maintains the
  > device trees, integrates each security patch release and builds its own hardening. Supported devices are those
  > whose bootloader can be relocked with ReproOS's verified-boot key.

### Q-1302 — broadest app compatibility; repackaged apps preferred; the user decides (2026-12-01)

- Decision (operator: "ReproOS tries to have as broad app compatibility as possible. We prefer repackaging the app (just like we prefer native reprobuild packages in the desktop edition), but we do support any possible means of getting any app that we can deterministically install and manage on the device (similar to our stance regarding third-party desktop packages). Ultimately, the user decides what to install on their device."): the image forces nothing from Google. Apps that ReproOS repackages natively are
  preferred; any other way of getting an app is supported when ReproOS can install and manage it deterministically
  (Google's Play apps installed by the user, microG-dependent or store-sourced apps included), as on the desktop
  with third-party packages. The user decides what is installed. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: reprobuild-pm `spec/ReproOS-Mobile.md` § "Platform" → "Google services" and the app-catalog sections;
  the app compatibility corpus of ROSMOB-M1. Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording (§ "Google services"):

  > The image carries no Google services. ReproOS aims for the broadest app compatibility: it prefers apps it
  > repackages itself, as on the desktop, and supports any other way of getting an app that it can install and
  > manage deterministically, including Google's own Play apps installed by the user. The user decides what is
  > installed on their device.

### Q-1303 — hardened mode is built on KVM with a minimal Rust VMM (2026-12-01)

- Decision: the recommended option. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: the ReproOS hardened-mode spec named in `Q-1303.md`. Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording, verbatim from `Q-1303.md`:

  **Drafted wording (option 2),** replacing the decision block: "Hardened mode runs each domain as a
  KVM guest under its own confined minimal Rust virtual-machine monitor. The host kernel keeps only
  what the host domain needs; network and USB drivers run in device domains. The specific monitor
  is settled by ROSHM-M1's measurements."

### Q-1304 — Both, one interface (2026-12-01)

- Decision: both hosting models (Metacraft-held and user-held cloud accounts) exist behind one provisioning interface, with the default as the drafted wording gives. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: the ReproOS specs named in `Q-1304.md`. Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording, verbatim from `Q-1304.md`:

  **Drafted wording (option 3):** "Both hosting models exist behind one infra resource. Metacraft-
  hosted instances run only on confidential VMs of third-party providers and are the default; a
  user may instead provision into their own provider account."

### Q-1305 — Ben's own identity (2026-12-01)

- Decision: modified apps on a user's iPhone are signed with the user's own Apple identity. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: the ReproOS specs named in `Q-1305.md`. Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording, verbatim from `Q-1305.md`:

  **Drafted wording (option 1),** replacing the decision block: "Apps on a user's iPhone are
  signed with the user's own Apple identity, held on the controller. A paid developer membership
  is the supported path; a free personal team works with weekly refreshes and the limits in the
  table."

### Q-1307 — Own devices only (2026-12-01)

- Decision: the user-defined store may patch and re-sign a proprietary APK only for the user's own devices, within the stated invariants. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: the ReproOS specs named in `Q-1307.md`. Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording, verbatim from `Q-1307.md`:

  **Drafted wording (option 2):** "On `androidStock` the bridge path is a patched and re-signed APK
  for the user's own devices. The patch may be published; the patched binary never leaves the
  user's store; the agent refuses a patch that ROSMCAT-I2 forbids."

- **Operator note, 2026-12-01:** "Please note that one of the goals of ReproOS would be to build open-source versions of
  app that are too difficult to patch due to thier licenses or other restrictions". Goal: where a closed app cannot
  reasonably be patched (its licence, integrity checks or other restrictions), ReproOS builds an open-source
  alternative for its catalog. This extends the patched-APK rule above. Sent to spec-writing-d3.

### Q-1306 — Play binaries through the user's own account, as a disclosed opt-in (2026-12-01)

- Decision (operator: "3, but if there is real risk, we shuold make the risky choice an opt-in and disclose the risk"): the catalog's default sources stay non-Play (F-Droid, upstream releases, source builds,
  APKs pulled from the user's own device). A user may opt in to fetching Play binaries through their own Google
  account; the opt-in states the risk before it is enabled. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: reprobuild-pm `spec/ReproOS-Mobile-Catalog.md` Tier 5 (Google Play), the catalog's source settings, the
  opt-in's consent screen. Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording (Mobile-Catalog Tier 5, replacing the decision):

  > By default the catalog does not access Google Play: an app the user has from Play reaches the catalog as an APK
  > pulled from the user's own device. A user may opt in to fetching apps from Google Play with their own Google
  > account. Before the opt-in is enabled, ReproOS states its risks: it breaks Google Play's terms of service, it can
  > get the user's Google account suspended, and it cannot obtain paid apps legitimately. The opt-in can be turned off
  > at any time, and it applies only to the account the user names.

### Q-1308 — Both; own domain preferred (2026-12-01)

- Decision: a public personal-cloud site may use a Metacraft-provided domain name or the user's own domain, and the user's own domain is preferred. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: the ReproOS specs named in `Q-1308.md`. Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording, verbatim from `Q-1308.md`:

  **Drafted wording (option 3):** "A public service uses a domain the user owns or, if the user
  prefers, a name under Metacraft's dedicated personal-site domain; beside the latter the UI states
  that Metacraft controls the name, though not the site."

### Q-1309 — Research milestone now (2026-12-01)

- Decision: the decentralised group VPN technology is chosen by a research milestone started now. Sent to spec-writing-d3 on 2026-12-01.
- Applies to: the ReproOS specs named in `Q-1309.md`. Public/private: reproos is public, and this question rests on private reprobuild-pm sources; the answer goes to the private reprobuild-pm specs, and nothing private is cited in a public repository.
- Drafted wording, verbatim from `Q-1309.md`:

  **Drafted wording for option 1** (metacraft-pm `milestones/Shared-VPN-Service.milestones.org`,
  new milestone): "Decentralised group transport study: evaluate candidates against ROAM-AREQ7's
  observation and VPN-A6/A7, measure latency and bandwidth cost on the reference desk, and record
  one recommendation for the operator. No implementation."

- **Operator note, 2026-12-01:** "I also have some existing research on VPNs and metadata-resistant messaging in the chat
  history of my chatgpt account which can probably be accessed". This is input for the VPN research milestone: the
  manager retrieves it. It is private and is never quoted in the public reproos repository.
- **Operator approval, 2026-12-01:** "Read via a browser profile": the operator approved reading their ChatGPT research
  on VPNs and metadata-resistant messaging read-only through a browser profile. The manager retrieves it for VPN-12.

### Q-1095 — separately built stackable-hooks shims chain their hooks (2026-12-01)

- Decision (operator: "The stackable hooks cooperation protocol should be designed the apps to chaind their hooks. A removed hook then just removes one step from the chain"): nim-stackable-hooks gets a cross-image cooperation protocol. Shims built separately and
  loaded into one process share one chain per hooked function: each hook calls the next step, and the last step is
  the original function. Removing a hook unlinks only its own step, in any order, and the chain keeps working; the
  patch is removed only with the last hook.
- Applies to: Inbox entry `re051/new:5` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d072/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. Deliverables: a ☐ Planned section in `docs/contributors/architecture.md`, a reprobuild-pm
  milestone for the protocol, and a test that loads two separately built shims hooking one function and removes them
  in both orders.
- Drafted wording, option 1 from `Q-1095.md` (it already describes the chain; the session adds the operator's removal
  rule where the draft is silent):

  **Drafted wording for option 1** (`docs/contributors/architecture.md`, new section after "Core Components"):

  > ## Cross-image cooperation ☐ Planned
  >
  > Shims built separately on this framework and loaded into one process share one hook chain per target function. The first shim to hook a target installs the patch. Every later shim joins that target's chain at its priority and installs no patch of its own. `callReal` reaches the original function whichever image installed the patch. A shim may leave the chain in any order. The patch is removed only when the last hook leaves. An image is unloaded only after no thread is executing any of its hook bodies. The chain is published through a process-wide registry whose ABI is versioned. A shim that finds an incompatible registry version does not install, and says so.

### Q-1096 — Serialize, refuse conflicts (2026-12-01)

- Decision: concurrent first consumers of a leased state serialize materialization under a per-record lock, and a conflicting request is refused with an error.
- Applies to: Inbox entry `re051/new:6` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d073/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1096.md`:

  **Drafted wording** (new bullet in §4.6 after "The in-use lock"):

  > - **The materialize lock** (`<record>.materialize`, exclusive, held across the provider calls of one create, update or replace). A consumer whose reuse decision is not "reuse" (no record, or a digest that does not match) takes it before calling the provider, then re-reads the record under it: a record another consumer completed meanwhile is reused. A consumer that would update or replace a state another consumer holds in use does not: it fails, naming the state and the holder. Lock order: in-use, then materialize, then record.

### Q-1097 — Bind to repro (2026-12-01)

- Decision: a run-edge's command dies with `repro` (a process-exit watch or Job Object), so the state's protection ends when the workload ends.
- Applies to: Inbox entry `re051/new:7` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d073/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1097.md`:

  **Drafted wording** (replaces the paragraph "The hold is the `repro` process's, not the command's" in §4.6):

  > The hold is the `repro` process's, and the command does not outlive it: `repro` starts a run-edge's command so that the command is killed when `repro` exits for any reason (Linux `PR_SET_PDEATHSIG` on a process group of its own, macOS a process-exit watch, Windows a Job Object closed with `repro`). So no command runs against a state whose hold has gone. A process the command detaches from that group is not a consumer (above).

### Q-1099 — Own provider, rooted (2026-12-01)

- Decision: a leased record is cleaned up by the provider of the build that made it, and the record is rooted so it stays reapable for its whole life.
- Applies to: Inbox entry `re051/new:9` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d073/Q4`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1099.md`:

  **Drafted wording** (replaces the resolution-order sentence in §4.2):

  > **Resolution order per record:** the provider artifact the record carries first — it is the build that made the resource — then a registration from this session whose attrs fingerprint matches the record's, then neither. A record roots the provider artifact it carries for as long as the record exists, so the artifact cannot be collected while a resource it made is unreaped.

### Q-1101 — Accept the LqStress A/B (2026-12-01)

- Decision: the LqStress A/B (5 of 10 base, 0 of 10 with the rule, 2 of 10 with the mutation) is accepted as the fail-first evidence for the class-initialisation rule.
- Applies to: Inbox entry `re051/new:11` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d074/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1101.md`:

  **Drafted wording for option 1** (§10a.11.6, first bullet): "A fail-first row: a generic class initialised from many threads at once, stopping on 796c665572 by this cause with the rule disabled by the knob. Where no such program replays to the burst, an A/B on a runnable program that counts this stop per arm, with n stated, stands in for it." Status line: "The class-initialisation state rule (§10a.11) is on recorder `agents` (`5dd000ebfd`)."

### Q-1102 — Signed SHA256SUMS (2026-12-01)

- Decision: a Linux portable tarball is authenticated by a `SHA256SUMS` file signed with the existing release key.
- Applies to: Inbox entry `re052/new:1` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d076/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1102.md`:

  **Drafted wording** (Packaging.md, channel 3, and the Content Security table of the repositories guide):

  > Each release publishes `SHA256SUMS` for its portable tarballs and `SHA256SUMS.asc`, a detached signature with the release GPG key (`gpg-key.asc`). A client verifies the signature, then the tarball's digest, before unpacking. `latest/` carries the same two files as the version it points to.

### Q-1100 — the remote dev-session control API requires TLS (2026-12-01)

- Decision: option 2, not the recommendation. `--http-allow-remote` binding stays, but a non-loopback listener
  serves only TLS; plain `http://` is allowed on loopback only, so the bearer token never crosses the network in
  clear. **The certificate details are the drafter's proposal:** by default the session generates a self-signed
  certificate and prints its SHA-256 fingerprint for the client to pin; `--tls-cert` and `--tls-key` supply a
  user-provided certificate instead.
- Applies to: Inbox entry `re051/new:10` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d073/Q5`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. The control API server, the CLI flags, and the IDE clients that connect remotely (they pin the
  fingerprint).
- Drafted wording (replaces the Bind restriction paragraph's last two sentences):

  > Any other host, including `0.0.0.0` and `::`, is refused unless the command also carries
  > `--http-allow-remote`, and then the listener serves only TLS (`https://`); plain HTTP is never served on a
  > non-loopback address. Without `--tls-cert` and `--tls-key`, the session generates a self-signed certificate at
  > start and prints its SHA-256 fingerprint, which a remote client pins; with them, it uses the user's certificate.
  > The bearer token therefore never crosses the network unencrypted.

### Q-1098 — the certifying run refreshes the lock first, then checks (2026-12-01)

- Decision: the revised option 1. The lock refresh (a re-pin that needs no solve) is the certifying run's first,
  serial step; the existing before-and-after content-id, `ctime` and sibling checks then cover every edge.
- Applies to: Inbox entry `re051/new:8` (`questions/inbox/re051-new.md`), and the batch entries it reconciles: `d073/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. (reprobuild-pm `Test-Certificates.md:564-596`).
- Drafted wording, from the analysis section of `Q-1098.md`:

  Drafted wording (replaces the ordering sentence at lines 564-568):

  > A lock-update node. When a plan contains at least one certificate-producing node, the engine runs one
  > lock-update node for the attested repository as the first step of the run, before any edge starts. The
  > before-run content id and the reference time of the `ctime` rule are taken when it completes, so the whole run
  > is judged by the before/after check of "One tested state".

  "**It changes no build input.**" then stays true without qualification.

### Q-1103 — `time-to-answer` accepts `auto` (2026-12-01)

- Decision: `time-to-answer` accepts `auto`, with `ConsentBoundary` as the hard floor.
- Applies to: Inbox entry `re052/new:2` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d076/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1103.md`:

  **Drafted wording** (Agent-Question-Automation.md, settings table and timeline):

  > `manager.time-to-answer`: duration, `off`, or `auto` (default `10m`). Under `auto`, a draft whose confidence is _settled by spec_, in a category `auto-answer` permits, is sent as soon as it is prepared; every other draft waits as for `10m`.

### Q-1104 — licence keys: the window is `accepted_until` alone; `valid_from` is dropped (2026-12-01)

- Decision: the operator's rule was "if `valid_from` adds a real option, keep it and extend the grammar". It adds none
  (nothing parses or plans it; an issue-time check protects nothing, since the key holder picks the issue time), so it
  is dropped. The four-field keyring grammar `key_id = hex [, status [, accepted_until ]]` stands; `bake.nim` learns the
  keyring form; the Rust consumer already conforms.
- Applies to: metacraft-dev-guidelines `policies/license-signing-operations.md` § The Verification Keyring (entry model,
  lines 389-396) and § The Keyring File; `infra/scripts/metacraft-license-signing/bake.nim`; the metacraft-pm record
  `issues/2026-11-30-the-licence-keyring-file-cannot-carry-the-valid-from-its-entry-model-says-verification-checks.md`.
- Drafted wording: as in `Q-1104.md` § "Operator's answer (2026-12-01) and the facts".

### Q-1105 — Agent-run renewal job (2026-12-01)

- Decision: host-service certificates signed by the development root are renewed by a renewal job the agent runs.
- Applies to: Inbox entry `re052/new:4` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d077/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1105.md`:
  - Drafted wording for (a), appended to § 4.1:

  "A host-service leaf (§ 2.1) is renewed by infra's renewal job, not by a superadmin. The job holds a renewal key that can re-sign only the names and addresses infra's inventory already lists for that host. It re-mints the leaf once a third of its validity remains, lands and deploys it, and passes only when the host's handshake presents the new serial. Adding a name is still a superadmin's act."

  The § 4 table row changes to: "| Minting authority | the org's superadmin group for new names; infra's renewal job for re-minting an existing host-service row |".

### Q-1106 — Pinned Debian + apt snapshot (2026-12-01)

- Decision: the shipping Linux x64 launcher is built from one immutable input, the digest-pinned Debian image with a pinned apt snapshot, as gated.
- Applies to: Inbox entry `re052/new:5` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d078/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1106.md`:
  - **Drafted wording (option 1), § Declared Debian shipping container:** "The shipping Linux x64 toolchain is one immutable input: the digest-pinned Debian image with its apt sources fixed to one `snapshot.debian.org` timestamp, so every install resolves the same packages. The size gate and `release.yml` both build in that container, and each run records the resolved package manifest. Packaging jobs admit a preinstalled Nix only when its version is in the set the workflow declares; any other Nix fails the job."

### Q-1107 — x86_64-darwin is withdrawn (2026-12-01)

- Decision: option 3, not the recommendation. CodeTracer ships no x86_64-darwin build: the owning flake stops
  advertising it, so three platforms have three gating CI legs, and the Marketing promotion's platform list and the
  download pages drop Intel Macs. The README's "untested platform" disclosure goes.
- **Scope check for the session:** the finding (`d078` #18) concerns the flake the Marketing build-test graph promotes
  (`Marketing-Complete-Original-Build-Test-Graph.md`). The decision as relayed also covers CodeTracer's download
  pages; confirm which flakes and pages advertise x86_64-darwin today and withdraw it from each.
- Applies to: Inbox entry `re052/new:6` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d078/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. The owning flake's `systems` list, its CI workflow legs, the README and the download pages.
- Drafted wording (§ Platform and live qualification, replacing its first sentences):

  > The owning flake advertises three platforms: x86_64-linux, aarch64-linux and aarch64-darwin. Each has a CI leg
  > whose result gates merge. x86_64-darwin (Intel Macs) is not supported: no build is published for it, and no
  > download page offers it.

  The session confirms the three platform names against the flake before applying.

### Q-1108 — CI App tokens are scoped per job; secret-receiving actions are pinned by SHA (2026-12-02)

- Decision: both rules. A job mints its App token (`actions/create-github-app-token`) with `repositories:` naming only
  the repositories it reads, and every action that receives a secret is pinned to a full commit SHA. The operator's
  question ("would this still work with a GitHub App, so PATs never have to be refreshed") was answered yes: the
  token is already App-minted, so nothing needs refreshing.
- Applies to: Inbox entry `re052/new:7` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d078/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1108.md`:
  - **Drafted wording (option 3), Cross-Repo-CI-Integration.md § GitHub App Token Provider:** "A job mints a token only for the repositories it reads: the mint passes `repositories:` naming them, and the token carries `contents:read` only. An action that receives the App's private key or any other secret is referenced by a full commit SHA with its version in a trailing comment (`actions/create-github-app-token@<sha> # v2.x.y`), and the reference changes only through dependency review." The launcher proposal then points to that section instead of restating the tag.

### Q-1109 — the Windows ARM64 leg waits for a native ARM64 Bash (2026-12-02)

- Decision: option 2, not the recommendation. The Windows ARM64 production leg runs a fully native ARM64 closure
  (Python, Git, direnv, Bash and its MSYS utilities). Emulated AMD64 Bash does not satisfy it, so the leg is not added
  until a native ARM64 Bash source exists; the plan records that as its external prerequisite.
- Applies to: Inbox entry `re052/new:8` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d078/Q4`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording (§ Native tools/environment, without Nix fallback, replacing the option-1 draft):

  > On Windows ARM64 every tool in the manifest is an ARM64 image: Python, ctypes, the Python DLL, direnv, Git, and
  > Bash with every MSYS utility it runs. A tool available only as an x64 image under emulation does not qualify.
  > Until a native ARM64 Bash and its utilities have a source, the Windows ARM64 production leg is not added.

### Q-1110 — root workspace verification is optional; HTTPS or SSH and the user's URL suffice by default (2026-12-02)

- Decision (operator: "It's fine to have this source of security features, but they should be optional. Quite often, workspace init is used to close private or public Github repos and HTTPS and SSH are enough of a assurance that we are talking to the right servers. The user explicitly provided the URL, so some level of trust is implied"): by default `repro workspace init <url>` trusts the root repository at the URL the user
  gave, authenticated only by its transport (HTTPS or SSH); nothing is pinned. Verification is an opt-in:
  `init --trust <key-fingerprint>`, or an HL-1 user or system layer naming the anchor per root URL (for managed
  machines). Once a root is pinned, any change to its signer list must be signed by the pinned set. Q-1202 is merged
  here.
- Applies to: Inbox entry `re052/new:9` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d079/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. reprobuild-pm `spec/Workspace-Settings-Files.md` §7 ("Open design problem") and
  `spec/Workspace-Manifests.md` § "Manifest Provenance and Verification"; WTA-M2.
- Drafted wording (`Workspace-Settings-Files.md` §7, replacing "Open design problem…"):

  > The root repository is trusted as the user named it: `repro workspace init <url>` relies on the transport
  > (HTTPS or SSH) to reach the right server, and pins nothing. Verification of the root is an opt-in. With
  > `repro workspace init <url> --trust <key-fingerprint>`, or with an HL-1 user or system layer that names an anchor
  > for the root URL, the anchor is stored in `.repro/` and the root's `[verify]` signer list must be signed by it;
  > from then on any change to that list must be signed by a key of the previously pinned set.

### Q-1111 — Allow-listed orgs only (2026-12-02)

- Decision: a freshly cloned `.envrc` is auto-trusted only for URL prefixes on a user-level allow-list; every other fresh clone needs explicit trust.
- Applies to: Inbox entry `re052/new:10` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d079/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1111.md`:

  **Draft wording for (c):** "Auto-trust covers only a directory the same command created by cloning, and only when its `url_prefix` is in the user's `[foreign_env] auto_trust_prefixes` (HL-1 user or system layer; never the shared settings file). Every other `.envrc` stays blocked and is listed in the command's report."

### Q-1112 — Account for it now (2026-12-02)

- Decision: the bootstrap trusted base is accounted for now, in the spec and its plan, rather than deferred.
- Applies to: Inbox entry `re052/new:11` (`questions/inbox/re052-new.md`), and the batch entries it reconciles: `d079/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1112.md`:

  **Draft wording for (a)+(b)** (append to §"Trusted root"): "The bootstrap is executed by a host Reprobuild, so that executor, the compiler and runtime it was built with, and the kernel it runs on are part of the trusted base alongside `hex0-seed`. The seed-only property covers the binaries the chain produces. The executor leaves the trusted base only through diverse execution: the chain is run again by an executor built independently of the first, and every output must agree byte for byte."

### Q-1114 — Earliest verified onset (2026-12-02)

- Decision: when two voice triggers fire, the one with the earliest verified onset wins.
- Applies to: Inbox entry `re053/new:2` (`questions/inbox/re053-new.md`), and the batch entries it reconciles: `d082/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, verbatim from `Q-1114.md`:

  **Recommendation:** option 1. Drafted wording, appended to `specs/Voice-Apps.md` § Arbitration:

  > Hits of different triggers within one utterance (one VAD segment) are one arbitration, and one utterance starts at most one session. The hub verifies the candidates in the order of their onsets; the first the verifier passes wins, and the others are dropped, their excerpts with them. A trigger word inside the winning excerpt is part of the request the winner receives.

  Gap record once decided: ledger `L-F4` (an integration test of the hub's arbitration).

### Q-1116 — `awaiting_first_request` (2026-12-02)

- Decision: a session that hangs before its first request is detected by the proxy and reported as `awaiting_first_request`, whatever the agent kind.
- Applies to: Inbox entry `re053/new:4` (`questions/inbox/re053-new.md`), and the batch entries it reconciles: `d084/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Recommendation and drafted wording, verbatim from `Q-1116.md`: Option 1. HD-AREQ2 asks for detection whatever the cause, and the proxy is the only detector that sees every agent kind. Drafted wording for the table, a new first row: "| `awaiting_first_request` | none: the capture session was opened and no request followed | the agent is stuck at startup (a prompt, a login, a crash loop) |". In the paragraph after the table: "`awaiting_first_request`, like `turn_ended`, is a halt only in an unattended session."

### Q-1118 — Active until landed (2026-12-02)

- Decision: a branch stays active in the AREQ ledger until it has landed, even when its milestones are complete.
- Applies to: Inbox entry `re053/new:6` (`questions/inbox/re053-new.md`), and the batch entries it reconciles: `d084/Q3`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Recommendation and drafted wording, verbatim from `Q-1118.md`: Option 1. Drafted wording for FM-AREQ43: "A branch is **active** while at least one milestones file declares it and has a milestone that is not completed, while a live session works on it, or while it holds an approved AREQ card that its repository's agentic mainline does not, until it lands or the operator withdraws the card."

### Q-1119 — Workspace-wide numbers, flag (2026-12-02)

- Decision: a proposed AREQ card takes the next free number of its namespace across every branch the ledger reads, and colliding cards are flagged.
- Applies to: Inbox entry `re053/new:7` (`questions/inbox/re053-new.md`), and the batch entries it reconciles: `d084/Q4`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Recommendation and drafted wording, verbatim from `Q-1119.md`: Option 1. Drafted wording: "A proposed card takes the next free number of its namespace across every branch the ledger reads, its pending writes included. Two different cards with one id on two branches are a collision: the ledger lists both, flagged, and an approval of either waits until the one that lands second is renumbered at its merge."

### Q-1117 — a prevented halt counts only when the stalled command succeeds (2026-12-02)

- Decision: option 1, not the recommendation. An anti-halting incident is confirmed only by the stalled command
  exiting 0, or by a re-run of it (same executable and arguments) started after the conclusion exiting 0. Nothing
  else counts as a prevented halt; there is no second "activity resumed" count in the metric.
- Applies to: Inbox entry `re053/new:5` (`questions/inbox/re053-new.md`), and the batch entries it reconciles: `d084/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. `Agent-Anti-Halting.md` and `Prevented-Halts-Metric.md`.
- Drafted wording (Agent-Anti-Halting.md):

  > The incident is **confirmed** by the stalled command exiting 0, or by a command the agent started after the
  > conclusion with the same executable and arguments exiting 0. Any other recovery, such as a different command
  > exiting 0 or a file written, leaves the incident open and is not a prevented halt.

  and Prevented-Halts-Metric.md: "Only `AntiHaltingResumeConfirmed` counts as a prevented halt."

### Q-1113 — Jules `--parallel` returns every session id (2026-12-02)

- Decision: a Jules submission with `--parallel N` returns all N session ids.
- Applies to: Inbox entry `re053/new:1` (`questions/inbox/re053-new.md`), and the batch entries it reconciles: `d080/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, from the facts section of `Q-1113.md`:

  Drafted wording (`docs/JULES_CLOUD_ADAPTER.md` § submitTask, and the `TaskSubmitResult` contract):

  > With `parallel: N` (at most 5), Jules starts N sessions for the same task. `submitTask` returns all of them:
  > `TaskSubmitResult.sessionIds` lists every session id (one entry when N is 1), and `sessionId` stays as the first for
  > compatibility. Each session is an ordinary Agent Harbor cloud session: status, results and pull work per id, and the
  > user picks the best one. `ah task cloud submit --parallel N` prints one "Session ID" line per session.

### Q-1115 — the resume summary is sent at once when a schedule or watcher would not be re-armed (2026-12-02)

- Decision: after an upgrade at an idle checkpoint, the resume summary is sent immediately when, after the items the
  agent re-arms by itself are omitted, it still names a schedule or a watcher; otherwise it waits for the next
  prompt. **This amends OD-17's "never starts a turn"**: OD-17 gains this one exception (the drafter's note that
  "nothing changes" in OD-17 is superseded).
- Applies to: Inbox entry `re053/new:3` (`questions/inbox/re053-new.md`), and the batch entries it reconciles: `d082/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. `specs/Live-Upgrades.md` § The resume summary and OD-17; ledger `L-F20`.
- Drafted wording, from `Q-1115.md`:

  **Recommendation:** option 1. Drafted wording, a new rule in `specs/Live-Upgrades.md` § The resume summary, after the checkpoint-upgrade rule:

  > - When the summary of a checkpoint upgrade still names a schedule or a watcher after the items the agent re-arms by itself are omitted, it is sent as soon as the first rule allows, as a recovery's is: the agent may have work due before anyone prompts it. This is the one case in which an upgrade at an idle prompt starts a turn.

  and OD-17 gains: "except that a checkpoint upgrade whose resume summary still names a schedule or a watcher the
  agent does not re-arm itself sends it at once (§ The resume summary)."

### Q-1120 — Resume from continuation (2026-12-02)

- Decision: a capped full listing reaches the tail by resuming from its continuation, since unchanged tail conversations keep their relative order.
- Applies to: Inbox entry `re053/new:8` (`questions/inbox/re053-new.md`), and the batch entries it reconciles: `d084/Q5`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Recommendation and drafted wording, verbatim from `Q-1120.md`: Option 1. Unchanged tail conversations keep their relative order, so a continuation through them is sound, and the reorder concern of §6.6 applies only to the front, which every run re-lists anyway. Drafted wording for §5.4: "A full listing that stops at the provider's cap keeps its continuation (Grok's page token, ChatGPT's offset) and its scan generation in `chat_sync_listings`; the next run lists the front as usual and then resumes the generation where it stopped. The generation is complete only when it reaches a page that ends the listing; until then no conversation is inferred deleted and `W` does not move. A continuation the provider no longer accepts restarts the generation from the front."

### Q-1121 — v2 AAD with session_kind (2026-12-02)

- Decision: the chat-history blob AAD moves to v2 and binds `session_kind`.
- Applies to: Inbox entry `re053/new:9` (`questions/inbox/re053-new.md`), and the batch entries it reconciles: `d084/Q6`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Recommendation and drafted wording, verbatim from `Q-1121.md`: Option 1. Drafted wording for §3.1: `aad: "AH/chat-history/blob/v2|{session_id}|{origin_kind}|{session_kind}|{provider}|{schema_version}"`, with "A row sealed under `v1` is opened with the `v1` AAD and re-sealed under `v2` on its next write."

### Q-1122 — Refuse + always base-check (2026-12-02)

- Decision: `repro infra apply` refuses a host the registry does not declare (exit 1, naming the host), and always runs the base check for every host.
- Applies to: Inbox entry `re054/new:1` (`questions/inbox/re054-new.md`), and the batch entries it reconciles: `d088/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, from `Q-1122.md`:

  **Drafted wording** (replacing the quoted sentence in §"Hosts whose system is managed elsewhere"): "A registry that does not declare the host is a refusal: the command exits 1 naming the host identity, the registry path and the hosts it declares, with nothing written, unless `--undeclared-host` is given. Without a registry the command still observes the host's base (§"Add-on hosts, the base check and system-scope selection") and refuses a distribution host, whose system objects must be declared in a registry before Reprobuild writes them." And in §"Add-on hosts...": replace "A host the registry does not declare is not checked." with "The base is observed for every host, declared or not."

  Tracker record: `reprobuild-pm/issues/2026-11-30-an-undeclared-host-identity-skips-the-managed-elsewhere-refusal-and-the-base-check.md`.

### Q-1125 — Preflight is fleet tooling's (2026-12-02)

- Decision: the committed runner census (`tools/runner-fleet-census.json`) gets no age limit that fails CI. Checking
  that a runner with the required labels is actually available is a scheduling-time preflight, and it belongs to the
  fleet tooling; the spec says so. (d083 had proposed recording the census's time and revision and warning past 14
  days, since CI cannot refresh the census itself; this option leaves that to the fleet tooling.)
- Applies to: inbox `re054/new:4` and `d083/Q2`; codetracer-pm's runner-selector test spec and
  `tools/runner-fleet-census.json`; the related record
  `issues/2026-11-30-the-runner-selector-guard-checks-each-runs-on-label-alone-and-passes-a-label-set-no-runner-carries.md`
  (`ccc6bfd9`, the label-set half, unaffected).
- Drafted wording (the census section, no draft existed):

  > The census records which runner label sets the fleet has; it is not evidence that a runner is free when a run
  > starts. Checking availability at scheduling time is the fleet tooling's job (its preflight), and CI does not fail
  > on the census's age.

### Q-1123 — Mode B runs a package's nimble build hooks as a monitored action (2026-12-02)

- Decision: option 2, not the recommendation. When a package's own `.nimble` has `before`/`after` hooks of `build`
  or `install`, or a top-level `exec()`, Mode B evaluates them with `nim e` on the `.nimble` (NimScript, never
  `nimble`) as one monitored action before the compile; its writes are declared outputs, so the generated files exist
  for the build. A `task` that no build hook calls is still not run.
- Applies to: Inbox entry `re054/new:2` (`questions/inbox/re054-new.md`), and the batch entries it reconciles: `d088/Q2`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. reprobuild-pm `spec/Language-Conventions/Nim.md` § "Mode B — Crude fallback" and § "Recognition";
  `spec/Nimble-Package-Catalog.md` NPC-AREQ23; the record
  `issues/2026-11-30-a-nim-package-whose-nimble-hooks-select-the-fallback-is-built-without-running-them.md`; reprobuild
  `conventions/nim.nim` (it must inspect the `.nimble` for hooks and `exec()`).
- Drafted wording, Nim.md § "Mode B — Crude fallback", replacing the Argv bullet's NimScript sentence:

  > **Hooks.** Before the compile, Mode B runs the package's `before build` hook and any top-level `exec()` by
  > evaluating its `.nimble` with `nim e` (NimScript; `nimble` is never invoked), as one monitored action whose files
  > written are its declared outputs; after the compile it runs the `after build` hook the same way. `install` hooks
  > run as part of the package's install edge. A `task` that no hook calls is not run.

  and NPC-AREQ23, replacing "are not run; a package whose `bin` depends on them has `has_hooks` and is refused":

  > are run as monitored actions by the Nim convention's Mode B (Nim.md § "Mode B — Crude fallback"); their outputs
  > are declared, so a package whose `bin` depends on them builds.

### Q-1124 — `.envrc` authorization binds every sourced input by default, configurably (2026-12-02)

- Decision (operator: "Ii believe we already have a spec for this which uses configuration to decide the behavior. 1 is the default"): the authorization covers, by default, every input the `.envrc` sources: the untracked
  `.env`, `../direnv-nix-flake-overrides/plugin/flake-overrides.bash` and the automatic sibling flake overrides
  (`NIX_FLAKE_OVERRIDE_AUTO=1`). A change to any of them makes `direnv exec` and the shell prompt again. How much is
  bound is a configuration setting.
- **The spec the operator remembers was not found.** Searched: reprobuild-pm `latest` (`Shell-Direnv-Hook.md`,
  `CLI/allow.md`, `Workspace-Settings-Files.md`), the codetracer-specs mirror and metacraft-dev-guidelines. The nearest
  texts: reprobuild-pm `spec/Shell-Direnv-Hook.md` § "Allow Database" (an allowed root records the BLAKE3 digest of its
  **recipe closure**, the project file and every module it imports, with `REPRO_DEV_ENV_AUTO_ALLOW=1` as the
  CI bypass), and `spec/Workspace-Settings-Files.md`, whose example names `[foreign_env] auto_load_envrc /
auto_load_flake` without defining it. The session checks with the operator which spec was meant, and otherwise
  places the setting in `[foreign_env]`.
- Applies to: Inbox entry `re054/new:3` (`questions/inbox/re054-new.md`), and the batch entries it reconciles: `d083/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'. codetracer-pm `spec/Testing/Solana-Declared-Nim-Environment-Trust.md` (it binds the tracked tree and
  the tracked `.envrc` only), build-decoder's later `direnv exec`, and the setting's owning spec.
- Drafted wording, **the drafter's proposal** (`Workspace-Settings-Files.md`, defining `[foreign_env]`):

  > `[foreign_env] envrc_binding` selects what authorizing a foreign `.envrc` covers. `"sourced"` (the default) binds
  > the digest of the `.envrc` and of every file it sources or watches, including untracked `.env` files, sibling
  > plugins and automatic sibling flake overrides; a change to any of them requires authorizing again. `"tracked"`
  > binds only the tracked tree and the tracked `.envrc`, and says that sourced untracked inputs are outside the
  > guarantee.

  and in Solana-Declared-Nim-Environment-Trust.md: the trust binding covers every input the locked `.envrc` sources,
  per `[foreign_env] envrc_binding` (default `"sourced"`), and build-decoder's later `direnv exec` is checked against
  that binding.

### Q-1127 — the inherited `CPATH` suffix is dropped (2026-12-03)

- Decision: the compiler step clears the inherited `CPATH`, so a header outside the declared profile (the measured
  decoy) can no longer be found before the system headers. The section is rewritten to the mechanism the workflow
  already uses, `--passC:-I<dir>` for each declared include directory and no `CPATH`.
- Applies to: codetracer-pm `Trace-Format-Declared-Native-C-Profiles.md` (the provenance boundary and the CPATH
  section), the native-C profile workflow, inbox `re054/new:6` and `d083/Q4`.
- Drafted wording (replacing the CPATH paragraph):

  > The compiler step runs with `CPATH`, `C_INCLUDE_PATH` and `CPLUS_INCLUDE_PATH` cleared. Each include directory of
  > the declared profile is passed as `--passC:-I<dir>`, so the compiler searches only the profile's directories and
  > its own system headers; an include directory inherited from the environment is never searched.

### Q-1128 — Trace-Writer-Shared-Library-Producer.md is approved as implemented (2026-12-03)

- Decision: the operator approves the spec and its amendment as implemented. **This is a named human approval**: the
  follow-up session sets the status line to Approved, naming Zahary Karadjov and 2026-12-03. The implementation
  (trace-format-nim `5802203` on dev, `e606c36` on agents) stands unchanged.
- Applies to: codetracer-pm `Trace-Writer-Shared-Library-Producer.md` and its amendment, inbox `re054/new:7` and
  `d083/Q5`.
- Drafted status line: `Status: Approved — Zahary Karadjov, 2026-12-03 (as implemented in trace-format-nim 5802203).`

### Q-1130 — Budget for a spare core (2026-12-03)

- Decision: the 69 µs per-operation pause budget holds when the writer has a spare core; the condition is stated with the budget.
- Applies to: Inbox entry `re054/new:9` (`questions/inbox/re054-new.md`), and the batch entries it reconciles: `d089/Q7`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, from `Q-1130.md`:

  Recommendation: (a). Draft for §8.1 "Budgets" and OQ-4: "pause ≤ 69 µs per operation in the
  recorder wherever each recorded thread's helper has a CPU; on a host with no spare core the bound
  is the inline fallback's, at most 33 chunk publications (DR-11)."

### Q-1131 — MUSTs + writer×reader matrix (2026-12-03)

- Decision: the conformance qualification is a release gate: every MUST has a non-vacuous check, and a writer-by-reader matrix runs.
- Applies to: Inbox entry `re054/new:10` (`questions/inbox/re054-new.md`), and the batch entries it reconciles: `d089/Q8`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, from `Q-1131.md`:

  Recommendation: (a). Draft, as a new first section of `conformance-testing.md`: "**Qualification.**
  A writer or reader of this format is conformant when every reference reader reads, from every
  reference writer, a non-empty fixture of every record family, and asserts the resolved entries, not
  identifiers or counts. Each such test is shown to fail against a deliberately broken input. A
  missing writer–reader pair, or a fixture whose emptiness makes an assertion vacuous, fails
  qualification." The two SHOULDs become MUSTs.

### Q-1132 — Reserved; readers derive (2026-12-03)

- Decision: the `meta.dat` totals fields stay reserved in a file written once at open, and readers derive the counts.
- Applies to: Inbox entry `re054/new:11` (`questions/inbox/re054-new.md`), and the batch entries it reconciles: `d090/Q1`. The entry text follows; options, recommendation and drafted wording are the confirming sessions'.
- Drafted wording, from `Q-1132.md`:
  - **Drafted wording for A.**
  - `internal-files.md` § "Extended Fields", add a note: "- `total_threads`, `total_events` and `total_checkpoints` are reserved: a writer writes `0` and a reader ignores them. The counts of a recording are derived from its members (`codetracer-specs` `CTFS-Binary-Format.md` §4.1). `start_time_unix_us` is the wall-clock time at open."
  - `CTFS-Binary-Format.md` §4.1 is replaced by the meanings only, without the second copy of the layout and without the history: "`internal-files.md` §"Extended Fields (flags bitmask)" specifies the bytes of `meta.dat`'s flag-bit-0 block. For an MCR recording: `total_threads`, `total_events` and `total_checkpoints` are written `0`; the thread count is the number of records in the per-thread family (§2.x), the event count is the sum of the per-thread streams' event counts, and the checkpoint count is the number of entries of the GEID index. `hook_profile` and `hook_strategies` name the active hook profile and mechanisms per the MCR multi-mechanism hooking spec."
  - **Gap plan after the answer:** an issue in codetracer-pm for `ct_trace_store` (stop writing totals at close) and for any reader that shows them.

### Q-1124 (update, 2026-12-03) — envrc authorization scope: the drafted setting is the decision

Supersedes the earlier Q-1124 entry's proposal. The operator asked to check the implementation first ("Try to check
the implementation code. If it's not implemented, use the drafted setting"). Reprobuild has `[foreign_env]
auto_load_envrc` / `auto_load_flake` (whether to activate a foreign env at all, default off) but no setting for what
an authorization binds. Decision: add `[foreign_env] envrc_binding = "sourced" | "tracked"`, default `"sourced"`
(the authorization binds every sourced input: the untracked `.env`, the flake-overrides plugin, the automatic sibling
overrides; a change re-prompts). Define it in Workspace-Settings-Files.md beside the two existing keys
(`types.nim:805-820`), and reuse the observed evaluation manifest the prompt key already computes
(`devEnvPromptWatchEntries`). Facts in `Q-1124.md` § "Implementation check".

### Q-1126 — the Cargo slot is not retired while in use (2026-12-03)

- Decision: option (a) now, with per-compiler target paths (option c) as the plan.
- Applies to: codetracer-pm `UI-Cargo-Output-Ownership.md` § The slot, `ci/lib/repro-cargo-slot.sh`, inbox
  `re054/new:5` and `d083/Q3`.
- Drafted wording (§ The slot): "The slot step refuses to retire `active` while any Cargo lock inside it is held,
  naming the holder's lock file."

### Q-1129 — a trace with unknown event kinds is refused: "needs a newer CodeTracer" (2026-12-03)

- Decision (operator: "Refuse. Fix the claim in the spec. The product should just state that the recording requires a more recent version of CodeTracer"): a reader that meets an event kind it does not know refuses the whole trace; there is no
  partial decode and no partial-success publication. The product states that the recording requires a more recent
  version of CodeTracer, naming the version when the trace records it.
- Applies to: trace-format-spec `trace-events.md` § Forward Compatibility (the skip-unknown-tags claim for tags >= 10
  goes), `rust-checked-finalized-reader-seam.md` (its ban on partial-success publication stands, without the
  exception), the readers' decode paths, the product's error surface, inbox `re054/new:8` and `d083/Q6`.
- Drafted wording, `trace-events.md` § Forward Compatibility (replacing the skip rule):

  > A reader that meets an event tag it does not know refuses the trace: it publishes nothing from it and reports
  > that the recording requires a newer reader. When the trace's metadata names the format version or the writer
  > version that produced it, the report names the CodeTracer version that reads it. A reader never skips an unknown
  > event, because the events after it may depend on it.

  and in the product (the open-trace error): "This recording needs a newer version of CodeTracer (version X or
  later)."

### Q-1010 — `safety-prompts` alone does not permit `continue` (2026-12-03)

- Decision: `safety-prompts`, which is on by default, only permits accepting a third-party agent's destructive-command
  prompt. It does not imply `continue`, so a session whose set is otherwise `none` is still not steered.
- Applies to: agent-harbor `specs/Agent-Question-Automation.md` § Category values and § Mapping onto
  `ConsentBoundary`; the Q-805 entry above (its "every other category implies `continue`" becomes "every other
  category except `safety-prompts`"); `crates/ah-rest-server/src/manager_consent.rs` `consent_permits`, which today
  treats any category other than `none` as permitting `continue` and must exclude `safety-prompts`; inbox `ed002/NQ-1`.
- Drafted wording (AQA, the new `continue` row's note): "Every other category except `safety-prompts` implies it."

### Q-1011 — the operator's "keep" approves a Proposed commit (2026-12-03)

- Decision (the operator's rule): a "keep" answer for an agent-written Proposed commit is the operator's approval. The
  follow-up session replaces the commit's "Proposed" status marker with "Approved — Zahary Karadjov, <date of the
  keep answer>".
- Applies to, now: agent-harbor `specs/Tenant-Data-Moves.md` (status note at lines 3-9; commits `dfb3bd39fc` and
  `5912521ce`, kept in Q-702 on 2026-11-30) and codetracer-specs' Seek-Based CTFS reader (commits `f943fed8` and
  `09befce6`, kept in Q-712 on 2026-11-30). Later: every Proposed commit the operator keeps (see § Standing rules).
- Drafted marker: `Status: Approved — Zahary Karadjov, 2026-11-30 (kept in Q-702).`

### Q-1136 — a partner link reaches the checkout as a parameter and a 30-day cookie (2026-12-03)

- Decision: option 1, with the recommended commercial policy (30 days, last click wins, recorded on the signal).
- Applies to: metacraft-pm `partner-program-portal.md` § Sales enablement setup (item 4), `billing-service.md`
  `POST /api/v1/checkout` (`partner_link` becomes a reserved metadata key), the product checkouts and the back-office
  ingestion (one gap record covers them).
- Drafted wording, verbatim from `Q-1136.md`:

  **Drafted spec wording (option 1),** to replace item 4 of `partner-program-portal.md` § Sales enablement setup:

  > 4. A partner link is `GET /l/{link}` on the portal. The portal records the click in `link_clicks` and redirects to the product's landing URL with `mcl_ref=<link id>`. The product keeps that value for 30 days from the click, the most recent click replacing an earlier one, and passes it to `metacraft-billing`'s checkout as `metadata.partner_link`. The back office records a `partner_checkout_link` signal from the completed checkout, with the link id as its `source_reference`, and decides attribution from the signal. `link_clicks` is evidence for disputes and abuse controls, never an attribution input.

### Q-1012 — the example-recordings lane moves to `@dev` like the other lanes (2026-12-03)

- Decision: option 2, not the recommendation. `example-recordings-downstream.yml` is called at `@dev` with the Q-961
  rule (it records `lane_workflow_revision`, and a manual rerun may set `lane-revision`); codetracer's revision under
  test comes from a pin file, as XRC-PHPREC-01's does, no longer from the `@` ref.
- Applies to: codetracer-pm `Cross-Repo-CI-Integration.md` § "example-recordings downstream lane" (its "At which
  revisions" bullet) and the lane's workflow (not yet pushed, per its status note); inbox `ed010/NQ-1`.
- Drafted wording (replacing the "At which revisions" bullet):

  > The lane calls `example-recordings-downstream.yml@dev` and records the workflow commit it resolved to, as every
  > reusable lane does (§ "Reusable lane workflows"). The codetracer revision under test is read from the lane's pin
  > file, as XRC-PHPREC-01's is, and passed as the `codetracer-revision` input.

### Q-1013 — every released build's local stores count as production (2026-12-03)

- Decision: option 2. Q-101's "no flatten in production" covers the local SQLite stores (`daemon.sqlite`, `state.db`)
  of every machine running a released build, not only hosted deployments: once a production release ships, the
  SQLite root is listed in `production_geneses.toml`, and those stores move only by forward migrations.
- Applies to: agent-harbor `specs/Local-State-Isolation.md` DBISO-AREQ17 and DBISO-AREQ21,
  `specs/Database-Promotion-Gates.md` § The flatten (Scope table, the SQLite row), `docs/Database-Migrations.md`
  rule 4, `production_geneses.toml`, DBISO-M10 (a SQLite forward path), inbox `ed014/NQ-1`.
- Drafted wording (DBISO-AREQ21, replacing "only for lineages that no production deployment runs"):

  > The flatten of DBISO-AREQ17 stays available only until the first production release of its lineage ships.
  > From then on the lineage's PostgreSQL and SQLite roots are both listed in `production_geneses.toml`, and every
  > store of that lineage, hosted or on a user's machine, moves only by forward migrations.

### Q-1014 — platform's issues move to their own pm repository (2026-12-03)

- Decision: option 3, not the recommendation. Platform's in-repo `issues/` moves to a pm repository of its own,
  separate from agent-harbor-pm. **For the session to propose:** the repository's name (for example `platform-pm`),
  its visibility (private, as platform is) and its creation; then the `platform` entry of `[[issues.tracker]]` points
  at it.
- Applies to: the Q-004 move plan (its milestones file gains a platform part, which it left out pending this answer),
  agent-harbor-pm `README.md` (PM-14 names where each family's issues live), the platform repository's `issues/`, the
  `[[issues.tracker]]` configuration, inbox `ed014/NQ-2`.
- Drafted wording (PM-14, after the agent-harbor sentence from Q-004):

  > platform files its issues in its own pm repository (`platform-pm`, private), not in agent-harbor-pm. Its
  > `[[issues.tracker]]` entry points there.

### Q-1015 — the recorder issues no internal calls at hook depth after bootstrap (2026-12-03)

- Decision (part 1, option C): following Q-944's "avoid it" approach, the recorder makes the calls whose results it
  needs (`getrlimit`, `getentropy`, `sigaction`, `shm_open`, `mkdir`, …) before the bootstrap capture, and removes the
  rest, so nothing at hook depth needs a recorded result and `.recint_band` goes. Calls with no pre-bootstrap form
  (the trace writer's `write`, its thread's creation) are the session's to list and resolve; each is reported back
  rather than kept in a band.
- **Open, not decided:** part (2), where detour stub pages are placed (captured kernel-picked VAs, deterministic
  reservation near each image, or the reserved region with a longer tier). The session brings it back as a question.
- Applies to: codetracer-pm `MCR-Recreation-API-v2.md` (the band), `MCR-Emulator-Replay-Contract.md`,
  `MCR-Bootstrap-Determinism.md` §1A.9.4, codetracer-native-recorder `ct_emulator/src/ct_emulator/ctfs_bridge.nim`
  (`recintBandHeadMatches` and the band arms), inbox `ed022/followup-1`.
- Drafted wording (replacing the band's description in the replay contract):

  > After bootstrap the recorder issues no system call at hook depth whose result replay would have to serve: what it
  > needs is obtained before the bootstrap capture and lives in the reserved region. There is no recorder-internal
  > band.

### Q-1016 — the in-flight word replaces "death by signal is loss" (2026-12-03; supersedes Q-615)

- Decision: the shim sets a per-thread in-flight word in shared memory (consumer-owned, so it survives the producer)
  before each hooked call and clears it after the event is published. A producer that died with its word set means
  event loss for the capture, graded by the loss-class contract (a lost write is Level 2). A death by signal alone
  is not loss: a tool that kills its own helpers keeps its cache hits when no word was left set. Cost: two stores
  per hooked call.
- Supersedes the Q-615 entry above (2026-11-30, "any death by signal is loss"); its drafted residual wording is not to
  be applied. io-mon's strict expected-failure test `e727c97`
  (`tests/linux/test_io_mon_kill_after_mutation_before_publish.nim`) stays the fix's test; io-mon's real-build
  oracle (battery D run A) keeps its current expectation.
- Applies to: io-mon `spec/io-mon-Lossless-Event-Capture.md` § the residual (lines 91-111), `spec/Monitor-Loss-Path-
Invalidation.md` (a loss-class row for a set in-flight word), the shim, the final merge, the reprobuild LF-7 record,
  inbox `ed028/N1`.
- Drafted wording (replaces the residual paragraph, "The residual is a producer killed after the real call returns
  ... The detection mechanism is not yet chosen"):

  > Each hooked thread holds an in-flight word in consumer-owned shared memory, set before the real call and cleared
  > after the event is published. The final merge treats a word left set by a dead producer as event loss of the
  > class named in §"Contract For Future Loss Classes" (a lost write is Level 2). A producer that dies by a signal
  > with no word set has lost nothing, and its capture is graded on what it published.

### Q-1134 — a trace embeds its active filter files (2026-12-03)

- Decision: option A. The recorder stores each active filter file's bytes, unchanged, as `filters/<sha256>`, and
  tooling checks each against its hash.
- **Open:** the operator asked "Are trace filters relevant only for materialized traces? I don't see how they could
  work for a memory recrator such as RR or MCR"; a fork is researching it. The session waits for that answer before
  extending the rule to memory recorders.
- Applies to: trace-format-spec § 7 (the filter provenance fields) and § 2 (out of scope), `internal-files.md`
  (the `filters/<sha256>` member); gap plan: a trace-format-spec issue and a codetracer-pm milestone item per Tier-2
  recorder (Python first, TF-M6).
- Drafted wording (§ 7, after the field list, from `Q-1134.md`):

  > The recorder also stores each active filter file's bytes, unchanged, in the member `filters/<sha256>`
  > (`internal-files.md`). Tooling audits a trace from those members, and checks each against its `sha256`.

### Q-1135 — `ct shell` uses instruction-0 injection (2026-12-03)

- Decision (operator: "Use the i0 approach. I guess it would be problematic on a mac where most executable lack the debugging entitlement neccessary for i0"): `ct shell` reaches every build child through the instruction-0 injection already built for
  the recorder (`MCR-Linux-Instruction0.md`, nim-stackable-hooks `platform-primitives.md`): it works for statically
  linked launchers and raw `execve` as well, with no dynamic loader needed. What is missing is applying it to every
  child of the shell's command.
- **macOS limit (for the session to verify):** a binary signed with the hardened runtime and without the
  `get-task-allow` entitlement cannot be injected at its first instruction, which covers most system and many
  third-party binaries. The session states the exact scope (SIP-protected binaries, hardened-runtime binaries) and the
  fallback: a child that cannot be injected is reported by name as not instrumented, never silently skipped.
- Applies to: codetracer-pm's `ct shell` spec (§ 1, § 2.2, § 3: the feature is unbuilt), `MCR-Linux-Instruction0.md`,
  the macOS `--attach=instruction0` path; gap plan: a codetracer-pm milestone with per-platform acceptance tests.
- Drafted wording (§ 1 and § 2.2):

  > `ct shell` instruments every process its command starts by injecting the recorder at the process's first
  > instruction (instruction-0 injection), whether the launcher is dynamically or statically linked and whether it
  > starts the child through `execve`, `posix_spawn` or a raw system call. On macOS a binary that refuses injection
  > (hardened runtime without `get-task-allow`) is not instrumented; at the end of each command the shell lists every
  > such process by path.

### Q-1018 — build-body exports use Nim's `*` marker (2026-12-03)

- Decision: `let x* = ...` marks a binding for export (follow-up of Q-629); the DSL macro strips the marker.
- Applies to: reprobuild-pm `spec/Project-DSL-Composition.md` § "Binding visibility" (the Decision Needed block),
  M3's reject test. Drafted wording: in `Q-1018.md`.

### Q-1019 — before A20, high-stakes hosts are not admitted through the full agent (2026-12-03)

- Decision: password-vault hosts, mainnet validators and comparable hosts wait for A20; other hosts may be admitted at stages
  2–3 (follow-up of Q-638).
- Applies to: reprobuild-pm `spec/ReproOS-Add-On-Mode.md` § 12.4 (D8 bullet) and the threat model's D8 "Until A20
  lands". Drafted wording: in `Q-1019.md`.

### Q-1020 — keep the stale-parent fallback, refuse on an old daemon (2026-12-03)

- Decision: a parent that is not live falls back to a host lease; a daemon below `SubLeaseMinor` makes the client exit
  1 naming the upgrade (follow-up of Q-670; removes `b49dc27a`'s old-daemon fallback).
- Applies to: `spec/RunQuota-Protocol-And-Client-Libraries.md` § Nested bridges, runquota client code and its test.
  Drafted wording: in `Q-1020.md`.

### Q-1134 (follow-up) — trace filters apply only to materialized traces (2026-12-03)

- Decision (operator: "Filters are only for materialized traces because materialized traces work even when we haven't
  recorded the full program. Details can be omitted anywhere. The spec should probably be renamed to hint at this more
  strongly and it should be explained in the opening paragraphs"): trace filters apply only to materialized traces
  (value-emitting recorders and materialized outputs), because a materialized trace stays usable with any detail
  omitted. MCR and rr recordings are not filtered. Embedding the filter files (the earlier Q-1134 decision) stands.
- Applies to: codetracer's `Trace-Filters.md`, renamed to say its scope (the session proposes the name, e.g.
  `Materialized-Trace-Filters.md`, and updates every link to it); its opening paragraphs explain that filters exist
  because a materialized trace works without the full program, and that full-memory recordings are out of scope.
- Drafted wording (the spec's opening paragraph):

  > Filters apply to materialized traces only. A materialized trace stays useful when any detail is left out, so a
  > recorder that emits values can drop whole scopes and redact values as it records. A full-memory recording (MCR,
  > rr) replays the program's whole memory and is not filtered.

### Q-1017 — a shared process library tears down unmonitored runs (2026-12-03)

- Decision: the spawn helpers (`child_process`, `spawn_guard`, `runquota_process`) and RunQuota's kqueue tree tracker
  move into one shared process library used by RunQuota, `ct test`, reprobuild and io-mon (io-mon depends on it, not
  the reverse). An unmonitored macOS `runquota run` tears down by the library's member list; no io-mon shims. The
  library's name and repository are the session's proposal (follow-up of Q-619).
- Residual, named in the spec: a short-lived intermediate that exits before the tracker records its child can leave
  that child untracked.
- Applies to: RunQuota's teardown and process specs, io-mon's process-tree guard spec, the macOS teardown text drafted
  for Q-619; gap plan: a milestone for the extraction with a `setsid()` escaper test on macOS.

### Q-1151 — H1 tracks a per-bucket split depth (2026-12-03)

- Decision: the bucket block's reserved bytes 2-7 record the depth of an out-of-turn split; addressing follows it
  (`hk mod 2^(d+1)`), and an in-turn split of such a bucket only advances `p` (follow-up of Q-976).
- Applies to: codetracer-trace-format-spec `ctfs-keyed-families.md` § 5.8.4 (Address; Insert step 1) and the issue
  record on H1's unkeyed hash and chain cap. Public repository: cite only public documents.

### Q-1022 — a changed plan id: interactive on a TTY, else hand over to `infra apply` (2026-12-03)

- Decision (operator: "Interactive if an interactive mode is detected (e.g. a real tty present) and not explicitly
  disabled by the user. Hand over to infra apply otherwise"): `repro anywhere --mode addon` asks on a real TTY unless
  interaction is disabled, and otherwise keeps the profile text and prints `repro infra apply --plan <id>`, exiting
  with its own code (follow-up of Q-968).
- Applies to: reprobuild-pm `spec/ReproOS-Add-On-Mode.md` §6.5.3 step 4 and `spec/CLI/anywhere.md` § "Exit Codes".
  The flag name `--no-interactive` and exit code 4 are the drafter's proposal. Drafted wording: in `Q-1022.md`.

### Q-1341 — a launch with its own endpoint is captured and forwarded (2026-12-03)

- Decision: the proxy captures the traffic and forwards it to the endpoint the launch named; it is no longer an
  exception (follow-up of Q-965).
- Applies to: agent-harbor `specs/LLM-Request-Capture.md` § "When capture runs" (the paragraph "A launch with its own
  endpoint is not wrapped by default") and `specs/LLM-Traffic-Sources.md` (the chosen-exception entry is removed).

### Q-1342 — an organization may cap each member (2026-12-03)

- Decision: the organization layer may set a per-member cap alongside the user's own cap; the lower applies
  (follow-up of Q-987).
- Applies to: agent-harbor `specs/Configuration.md` § `[captcha-solver]` (a per-member key such as
  `monthly-cap-per-user-minor`) and Browser-Command.md § "Solving a captcha", step 5. Milestone AQ12 is unaffected.

### Q-1343 — the captcha overcharge proposal is approved (2026-12-03)

- Decision: the operator approved the drafter's Proposed text: an over-limit cost is counted, audited as
  `captcha_overcharged`, and the provider is suspended for the organization until an administrator re-enables it.
- Applies to: agent-harbor Browser-Command.md § "Solving a captcha" (the paragraph after "the cost it reports replaces
  the reservation"): the "Proposed" marker becomes "Approved — Zahary Karadjov, 2026-12-03" (Q-1011's rule); AQ12's
  last deliverable.

### Q-1344 — compute idleness alone suspends a hosted session (2026-12-03)

- Decision: keep the substrate rule (not the recommendation): an open tab does not hold compute; the tab shows the
  suspended state and resumes on the next operation that needs compute. Narrows Q-1203.
- Applies to: the CodeTracer hosted-session spec that carries Q-1203's "Keep-alive" text (rewrite it as a resume
  offer, not a keep-alive) and the web UI's heartbeat. The shared substrate specs are unchanged.
- Drafted wording (replacing Q-1203's "Keep-alive" paragraph):

  > A hosted session's compute is suspended by the interactive-session substrate when it has been compute-idle for
  > its flavour's idle period; an open tab does not hold compute. While a tab is visible it sends a heartbeat, so a
  > suspended session is shown as suspended there and resumes on the next operation that needs compute.

### Q-1310 — `--verify` reports replay fidelity (2026-12-03)

- Decision: `replay complete` requires the replayed exit (kind and value) to equal the recorded one; the process still
  exits with the child's code.
- Applies to: codetracer `MCR-Emulator-Replay-Contract-Windows.md` § "The `--verify` replay verdict" and
  `ct_cli/src/ct_cli/replay_verdict.nim`, with a test for a recorded nonzero exit replayed faithfully.

### Q-1021 — a lost floor is recovered from the sink, else the producer (2026-12-04)

- Decision: the evidence sink's applied-sequence record first; when it has none, a producer-signed, nonce-bound
  recovery response. A19 builds both; nothing is applied until one answers (follow-up of Q-954).
- Applies to: reprobuild-pm `spec/ReproOS-Add-On-Mode.md` (the floor-recovery rule) and milestone A19. Drafted
  wording: in `Q-1021.md`.

### Q-1312 — acceptance runs refuse a `bb` override (2026-12-04)

- Decision: developer precedence is unchanged; the acceptance entry point refuses an effective `bb` that is not the
  locked wrapper and records what it ran; a control supplies a protocol-compatible wrong binary.
- Applies to: the codetracer-pm spec named in `Q-1312.md` (inbox `d075/Q3`) and its acceptance tests.

### Q-1313 — every caption number must agree (2026-12-04)

- Decision: every displayed number agrees with the data; source-present positioned subjects get an exact census
  from the engine's arrivals, not the DOM.
- Applies to: the codetracer-pm spec named in `Q-1313.md` (inbox `d075/Q4`).

### Q-1314 — divergence sampling takes final blocks only (partial, 2026-12-04)

- Decided: sample only final blocks (at or below the family's finality depth).
- Open (do not apply yet): the operator said "Blocks have hashes. We should not key anything on block height"; a fork
  checks whether the sampler or corpus keys on height. The pinning and sample-class parts wait for that result.

### Q-1314 — production samples are pinned by block hash; final blocks only (2026-12-04, supersedes the partial entry)

- Decision: every production sample is pinned by chain id, block hash and parent hash, and nothing in sampling, the
  corpus or the divergence rate is keyed on block height. The sampler takes only final blocks, by the chain's
  configured `finality.rule`. A sample whose block left the canonical chain is `orphaned`, never `divergent`;
  `unavailable` and `infrastructure` are reported beside the rate; the rate is `divergent / (divergent + matched)`;
  only `divergent` samples are promoted into the corpus (raw failures kept).
- Facts: nothing is keyed on height today; samples are keyed by transaction hash alone, so a reorganized-away sample
  re-resolves to another inclusion and is counted as a divergence (Q-1314.md, facts section).
- Applies to: codetracer-pm `spec/Testing/Blockchain-Recorder-Test-Suites.md` §5 and §6 (sampling, canary), and
  `spec/BlockTracer/Trace-Processing.md` §5.3 (divergence signal).
- Open for the owner: the downgrade threshold (rate and window) that marks a chain down.

### Q-1311 — per-object recordings refuse unordered atomic sites (2026-12-04)

- Decision: record-time refusal naming the regime and site count, suggesting the total-order regime; no recording that
  cannot replay is made.
- Applies to: the codetracer-pm spec named in `Q-1311.md` (inbox `d075/Q2`) and the recorder's pre-recording scan.

### Q-1315 — the GPUI capture lane waits, then escalates (2026-12-04)

- Decision: `--quit-after-ms` plus a 30 s grace (proposed); then `hung app`, SIGTERM to the lane's own PID, SIGKILL
  after 5 s, reap, restore the shim; never green.
- Applies to: the codetracer-pm spec named in `Q-1315.md` (inbox `d075/Q6`) and the capture lane.

### Q-1316 — glibc 2.31 floor, as an organisation-wide policy (2026-12-04)

- Decision: glibc 2.31 floor for the portable tarball's glibc-linked objects (RHEL 8 via the musl tarball), and a new
  metacraft-dev-guidelines policy for all distributed Linux software; Packaging.md points to it.
- Applies to: agent-harbor `specs/Packaging.md` § Supported Linux systems (the drafted sentence of `a49419b46`, its
  "Decision Needed" note removed, plus a link to the policy), `docs/Linux-Binary-Portability.md`, and a new
  metacraft-dev-guidelines policy section. Drafted policy wording: in `Q-1316.md`.

### Q-1317 — a one-host failure is unexplained, not exempt (2026-12-04)

- Decision: a new failure on one host counts against the change when it is in the code the change touches, unless the
  test passes on that host at the change's base revision.
- Applies to: metacraft-dev-guidelines `policies/branching-policy.md` § "Test Scope: Focused on `agents`, Complete at
  Promotion".

### Q-1314a — a chain is down above a 10% divergence rate (2026-12-04)

- Decision (operator: "A rate threshold, must be quite a bit higher - e.g. 10%. We display the rate on the chain info
  page if non-zero."): debug-down when the divergence rate over 24 h exceeds a configurable threshold, default 10%;
  any non-zero rate is shown on the chain info page.
- Applies to: codetracer-pm `spec/BlockTracer/Trace-Processing.md` §5.3 and the chain info page spec. Drafted wording:
  in `Q-1314a.md`.

### Q-1318 — a mandatory bounded park (2026-12-04)

- Decision: the consumer parks on the wait word with a mandatory bound; never busy-polls.
- Applies to: `RunQuota-Shared-Memory-Structures.md` § "The signalling rule" (drafted wording in `Q-1318.md`).

### Q-1319 — nim-shm-queue recovers a stuck ticket by owner and deadline (2026-12-04)

- Decision: reservations carry their owner; a ticket unpublished past a short, configurable deadline is skipped
  (counted, owner recorded), whether its writer died or is wedged. The record of 2026-11-16 is resolved by it.
- Applies to: nim-shm-queue `README.md` (Layer 1), nim-shm-lease `README.md` §M7 (the repair now exists), the record
  `reprobuild-pm/issues/2026-11-16-shm-queue-ring-drain-stalls-for-good-on-a-producer-killed-between-reserve-and-publish.md`,
  and a milestone for the owner anchor. Drafted wording: in `Q-1319.md`.

### Q-1320 — the crumb shows the page's workspace (2026-12-04)

- Decision: on a workspace's own pages the crumb is that workspace's, though it is not the selected one.
- Applies to: WSIX-AREQ8 (drafted wording in `Q-1320.md`).

### Q-1321 — the inbox explanation strip stays in the status bar (2026-12-04)

- Decision: the strip lives in the status bar, as built. Applies to STAT-3 (drafted wording in `Q-1321.md`).

### Q-1323 — operator supply counts the load eligible people can serve (2026-12-04)

- Decision: `O` counts the load the eligible people can serve; the proposed attribution and display answer stands.
  Applies to Fleet-Balance `Balance-Model.md` § Operator supply (drafted wording in `Q-1323.md`).

### Q-1324 — VCS metrics pin Git attributes to the repository (2026-12-04)

- Decision: `check-attr` ignores global and system attributes, so only the commit's `.gitattributes` decide;
  VAM-AREQ2 holds. Applies to the VCS metrics spec's attributes amendment (drafted wording in `Q-1324.md`).

### Q-1325 — prices are published in every currency; the floor uses them (2026-12-04)

- Decision (operator: "We publish prices in all currencies. this is not different than the situation where agent
  harbor's team own pricing moves"): a non-USD bundle's floor is the published price in its currency; no exchange-rate
  rule; price changes reach Partners with the Q-1071 notice. Not the recommendation.
- Applies to: platform contracts Schedule F §8 and form D13 (drafted wording in `Q-1325.md`), and Schedule A
  (published per currency).

### Q-1326 — the liability cap counts every commission earned (2026-12-04)

- Decision: every Commission earned, however settled, counts toward the cap. Applies to the Partner Agreement's
  liability clause (wording in `Q-1326.md`).

### Q-1327 — prepaid commission is earned a twelfth a month (2026-12-04)

- Decision: ratably, one twelfth per month of service. Applies to the commission schedule, Schedule B § 8 and
  PA § 14.7(b).

### Q-1328 — customers move at a Partner's exit only by their own choice (2026-12-04)

- Decision: no bulk mapping; the D9 notice carries a per-customer migration token bound to the opaque ID. Applies to
  the Partner exit provisions and form D9.

### Q-1322 — away work is verified by a real fall in the share (2026-12-04)

- Decision: `verified` only when the share falls below `clear-share` with the prerequisites met; otherwise
  `inconclusive` (a new state), offered again after the next span.
- Applies to: Fleet-Balance `Away-Hours.md` (lifecycle rows) and `Remedies.md` § Lifecycle (drafted wording in
  `Q-1322.md`).

### Q-1329 — the first error of a new key is reported early (2026-12-04)

- Decision (the broker's pick, accepted): the first occurrence of a new aggregation key in an hour is sent at once,
  after a short random delay; the hour's count follows at its end.
- Applies to: the error-reporting spec named in `Q-1329.md` (the hourly aggregation, the per-installation limit and
  the 32-key bound, re-derived), client path BI5 and its test.

### Q-1331 — D6 (source posture) stays open (2026-12-04)

- Decision (the broker's pick, accepted): licence files describe today's release only; the `Website-IA.md` § 5 gate
  holds the source-posture pages; the Partner Program text of `5f0cebc` reverts to "subject of the licensing-track
  decision".
- Applies to: platform `specs/Marketing/Commercialization-Options.md` § 6 (D6), `Website-IA.md` § 5, the Partner
  Program spec.

### Q-1332 — Enterprise is bought self-serve (2026-12-04)

- Decision (the broker's pick, accepted): checkout like Team; "Start Enterprise" primary, "Talk to us" for the custom
  tier.
- Applies to: platform `specs/Platform-Commercial.md` § 2.1 and § 3.4, `specs/Marketing/Website-IA.md` § 2, the
  onboarding and subscription pages (and `SubscriptionPage.stories.tsx`), a Stripe checkout for the Enterprise price.

### Q-1333 — a stale explicit `X-AH-Team` is refused (2026-12-04)

- Decision (the broker's pick, accepted): `403`, like `X-AH-Tenant`; only the stored hint falls back to the first team.
- Applies to: the team-selection spec named in `Q-1333.md` and its handler and test.

### Q-1334 — vault audit rows go through an outbox in the same transaction (2026-12-04)

- Decision (the broker's pick, accepted): an audit intent row in the request transaction, delivered to `audit_events`;
  no committed write is unaudited. **Supersedes the 2026-09-24 owner decision's ordering** ("each audit row is written
  after it commits") for this rule.
- Applies to: Hosted-Tenant-Isolation rule 1, Organizations-and-Teams, Executor-Enrollment and the vault spec that cite
  it, and `ah-vault-sync`'s `audit.rs` and handlers.

### Q-1330 — sign-in limits per account and source IP (2026-12-04)

- Decision: 5 attempts per 60 s per (source IP, account), plus a higher per-IP ceiling (e.g. 60 per 60 s).
- Applies to: `auth_handlers.rs`, the support runbook § A1 (drafted wording in `Q-1330.md`) and the audit § 2.4.

### Q-1336 — background grants: reject obvious errors, re-check and alert at each start (2026-12-04)

- Decision (operator: "we cannot assume that something configured correctly once will stay correct as the fleet
  circumstances change. Appropriate notifications and alerting mechanisms should be employed in the UI"): consent
  refuses grants with no tab-independent driver or no Background-capable executor; each background start re-checks,
  fails with a named error, and raises an inbox item plus an alert for the grant's owner.
- Applies to: platform `specs/Third-Party-Web-Integration.md` (consent and scheduling; the milestones' `:next_steps:`
  clause (1) and M28 unit 5), the inbox and alert specs for the notification. Drafted wording: in `Q-1336.md`.

### Q-1338 — a static design review does not end refinement (2026-12-04)

- Decision: the review records `mode`; only a rendered review meeting the threshold ends the rigid loop early.
- Applies to: `ah-lib/workflows/design/review.md` and the review JSON schema (drafted wording in `Q-1338.md`).

### Q-1335 — owner quorums scale with the number of owners (2026-12-04)

- Decision: a sole owner adds owners and enforces SSO alone, with step-up 2FA and a hardware-key break-glass credential
  as the recovery path; the two-person quorums apply from two owners on. EAC § 6.2 points at ECP § 3.2.
- Applies to: platform `Enterprise-Control-Plane.md` § 3.2 and § 3.3, `Enterprise-Admin-Console` § 6.2, the owner-grant
  and SSO-enforcement handlers and tests. Drafted wording: in `Q-1335.md`.

### Q-1339 — EXECUTE on the read accessors for the two constant-true roles (2026-12-04)

- Decision: `ah_executor_gateway` and `ah_badge_service` get EXECUTE on `current_org_id()` and `current_user_id()`
  only; one PUBLIC floor stays.
- Applies to: `specs/Hosted-Tenant-Isolation.md` (§ "The forced tenant floor", § "Enforcement gaps", § "Badge service
  relations"), ah-migrate's RLS migration, platform `rls.sql`, milestone M5 (Batch 14).

### Q-1340 — hosted PostgreSQL gets a corpus and a three-release rollback test (2026-12-04)

- Decision: not the recommendation: a `pg_dump` corpus and rollback tests against the newest three releases, reversing
  the 2026-10-25 exclusion (noted in the Q-101 entry).
- Applies to: `specs/Database-Promotion-Gates.md` (a new `### Hosted rollback` under § "Fixtures", open question 3),
  the DBISO milestones (a new item for the corpus and the test matrix). Drafted wording: in `Q-1340.md`.

### Q-1000 — commit 84f7cf69 is kept and approved (2026-12-04)

- Decision: the operator's approval (Q-1011's rule); the Proposed marker becomes "Approved — Zahary Karadjov,
  2026-12-04".
- Applies to: the reprobuild-pm RunQuota spec changed by `84f7cf69` (the first-run memory cap).

### Q-1337 — the AHR is the notification queue's durable log (2026-12-04)

- Decision: every notification event is recorded in the session's AHR; the SQLite queue is an index rebuilt from it;
  a cursor past the tail is refused with a distinct error.
- Applies to: the agent-harbor notification-queue spec named in `Q-1337.md` (inbox `d122/Q-d122-2`), the AHR event
  catalogue, and the queue's rebuild path and test.

### Q-1001 — commit 528058d0 is kept and approved (2026-12-04)

- Decision: the operator's approval (Q-1011's rule); the Proposed marker becomes "Approved — Zahary Karadjov,
  2026-12-04".
- Applies to: the reprobuild-pm spec changed by `528058d0` (`repro store materialize` refuses a destination inside its
  source).

### Q-1008 — imported passkeys sign under a hub signing lease (2026-12-04)

- Decision: one holder at a time with a short expiry and a fencing number; the counter is read and returned under the
  lease; a zero counter is allowed per provider where a probe shows the relying party accepts it.
- Applies to: agent-harbor `specs/Passkey-Credential-Importer.md` § Use: unattended sign-in (Counter), the hub's
  lease API, and a two-device counter test.

### Q-1023 — no secrets on argv, in any profile (2026-12-04)

- Decision: typed delivery (environment from a file, stdin, a file descriptor); the runner profile moves to
  `ACTIONS_RUNNER_INPUT_TOKEN`; `@FILE:` only for non-secrets. Closes the argv case in every profile, not only
  `hardened` (a deliberate exception to Q-503's split).
- Applies to: the reprobuild-pm specs and records named in `Q-1023.md` (inbox `ed032/N-503a`), every profile that
  passes secrets today, and the runner profile.

### Q-1024 — provisioned secrets use authenticated HPKE (2026-12-04)

- Decision (the broker's pick, accepted): HPKE `auth`/`auth_psk` with the sender key pinned in the measured
  configuration.
- Applies to: reprobuild-pm `spec/ReproOS-Remote-Attestation.md` §8, §8.1, §11 (MITM row), and the record
  `issues/2026-11-29-the-attestation-agent-installs-any-secret-encrypted-to-its-public-ephemeral-key-so-a-relay-can-substitute-one.md`.

### Q-1026 — the canonical classifier takes a scope descriptor (2026-12-04)

- Decision (the broker's pick, accepted): file, package or qualified code object, as `ScopeQuery` does; §6 caches per
  code object where `obj` rules exist.
- Applies to: codetracer-trace-format-spec §10 and §6 (Trace-Filters, inbox `re034/new:2`).

### Q-1027 — calls across a skipped scope attach to the nearest traced ancestor (2026-12-04)

- Decision (the broker's pick, accepted): nearest traced ancestor, plus a pairing rule for unwinds through skipped
  frames.
- Applies to: codetracer-trace-format-spec (the skipping rules) and the record
  `issues/2026-11-29-skipping-a-scope-does-not-say-where-calls-and-returns-across-the-skipped-frame-attach.md`.

### Q-1028 — the JS recorder records a return on completion; unwinding stays Phase 2+ (2026-12-04)

- Decision (the broker's pick, accepted): one return after any `finally`; exception unwinding is not in the MVP.
- Applies to: the codetracer-pm JS recorder spec and the record
  `issues/2026-11-29-js-recorder-records-two-returns-when-finally-returns-and-none-for-a-frame-an-exception-leaves.md`
  (the unwinding half stays open as Phase 2+).

### Q-1025 — trace filter value policies compose by appending (2026-12-04)

- Decision: an omitted `value_patterns` keeps earlier patterns; relaxing an earlier redaction must be explicit.
- Applies to: codetracer-trace-format-spec (Trace-Filters, the composition rule), the loader in `src/loader.rs`, and the
  record `issues/2026-11-29-a-later-filters-exec-only-rule-drops-an-earlier-filters-redaction-patterns.md`.

### Q-1031 — at a window reset, carried spend is charged to the next window (2026-12-04)

- Decision (the broker's pick, accepted): each live session's projected spend beyond the reset counts in the next
  window.
- Applies to: agent-harbor `specs/Credentials-Management.md` § Five-hour admission and
  `crates/ah-credentials/src/admission.rs`; MAS-AREQ2's measure is for the session to state.

### Q-1032 — policy classes are planned jointly (2026-12-04)

- Decision (the broker's pick, accepted): joint planning over shared accounts; every selector honours every class's
  holds; `reserve_plan` rows keyed by class.
- Applies to: agent-harbor `specs/Credentials-Management.md` § Placement, Policy classes, and the planner.

### Q-1033 — `os=` and `role:` selectors resolve in the sender's scope (2026-12-04)

- Decision (the broker's pick, accepted): the sender's workspace or campaign, with a stated many-match policy (the
  session proposes refuse, ask or fan out).
- Applies to: agent-harbor `specs/Cross-Agent-Messaging.md` (recipient selectors).

### Q-1029 — each shell event line names its producer (2026-12-04)

- Decision: `p=$BASHPID seq=N` on every FD-3 line; the writer maps producers to CTFS threads; no CTFS format change, but
  the Rust binding exposes the thread calls.
- Applies to: the codetracer-pm shell recorder spec named in `Q-1029.md` and the CTFS Rust binding.

### Q-1030 — a shell recording ends at the root script's exit, with a bounded drain (2026-12-04)

- Decision: late events are accepted for a bounded time and marked late, then dropped and counted.
- Applies to: the codetracer-pm shell recorder spec named in `Q-1030.md`.

### Q-1034 — a lost Homeostate dispatch is reconciled by key (answered 2026-12-04)

- Decision (the broker's pick, accepted): re-send under the same `Idempotency-Key` until `ResendGiveUpSeconds`, then
  `response_lost`; keep its trace and report directories until reconciled.
- Applies to: the platform Homeostate dispatch spec (§9.1, the Incidents page and CLI rows in §9 and §14,
  C-DISPATCH-5), and Agent Harbor's statement of its key retention window.

### Q-1035 — a bare `Acknowledge` never answers an expected response (answered 2026-12-04)

- Decision (the broker's pick, accepted): `/respond` refuses it; the notification stays `AwaitingResponse`.
- Applies to: the agent-harbor notification spec named in `Q-1035.md` and the d015 confirmation plan's test.

### Q-1036 — PgBouncer: peer on the socket, SCRAM over TCP (answered 2026-12-04)

- Decision: `peer` for Unix-socket clients; SCRAM via `auth_query` under a module-provisioned `auth_user` for TCP.
- Applies to: agent-harbor's NixOS module (PgBouncer HBA and auth settings) and its README's production section.

### Q-1037 — an Aztec ChainSnapshot carries everything needed to resume (answered 2026-12-04)

- Decision (the broker's pick, accepted): queued transactions, unsealed L1-to-L2 messages and facade-registered
  contracts are in the snapshot; the round-trip test covers each.
- Applies to: the codetracer-pm BlockTracer Aztec snapshot spec (the F21 remainder of `reports/d021`).

### Q-1040 — Windows IOCTL replay: reviewer error (2026-12-07)

- Decision (the operator's correction): replay serves every `NtDeviceIoControlFile`/`NtFsControlFile` from the
  recording and hard-fails on a consume failure (`MCR-Emulator-Replay-Contract-Windows.md:12089`); later reads are
  recorded calls too, so no device state is recreated and no per-code policy is needed. The finding (re041/new:2,
  d030 F15) closes as a reviewer error; no spec change. The real record-side capture gap stays in codetracer-pm
  `issues/2026-11-30-windows-device-io-control-captures-output-only-on-status-success-and-drops-warning-partial-output.md`.

### Q-1038 — the load balancer's multi-host transport is specified first (2026-12-07)

- Decision (not the recommendation): the owning spec defines the backend transport (authenticated TLS or a named
  private network), then the NixOS module enforces it.
- Applies to: agent-harbor `specs/Durable-Execution-State-and-HA.md` (replicas behind a load balancer) or the
  load-balancer spec, and `services.agent-harbor.load-balancer`; M10's "private network" gate is re-checked.

### Q-1039 — `bootevt.bin` gets a version bump; one class bit per slot (2026-12-07)

- Decision (not the recommendation): a format version bump, bit flags kept with exactly one class bit required, and a
  run binding for the sidecar.
- Applies to: the codetracer-pm spec of `bootevt.bin` named in `Q-1039.md`, its reader and writer.

### Q-1041 — the binary cache gets a multi-tenant authorization design (2026-12-07)

- Decision (operator: "Specify it. Existing nix binary cache designs may be used as influence here. I know that Cachix
  has user authentication for example"): a multi-tenant authorization section with branch-scoped write namespaces,
  modelled on existing Nix caches (Cachix: per-user and per-cache tokens, read and write scopes, signing keys). The
  launch copy stays.
- Applies to: reprobuild-pm `spec/Binary-Caches.md`.

### Q-1043 — early CPU-identity readers are matched by creation provenance (2026-12-07)

- Decision (not the recommendation): each founding thread's creation provenance is recorded and replay threads are
  matched by it; no refusal.
- Applies to: the codetracer-pm macOS recorder spec named in `Q-1043.md` (inbox `re043/new:1`).

### Q-1044 — a turn owner's creator chain is released now (2026-12-07)

- Decision: release the nearest runnable ancestor until the chain's creations complete; refuse cycles and inconsistent
  creation records; test three generations.
- Applies to: the codetracer-pm replay scheduling spec named in `Q-1044.md` (inbox `re043/new:2`).

### Q-1045 — writes in flight at exit are published at the exit barrier (2026-12-07)

- Decision: inside the contract; the disclosed exception goes.
- Applies to: the codetracer-pm recorder spec named in `Q-1045.md` (inbox `re043/new:3`).

### Q-1046 — Journal in the reconciler (2026-12-17)

- Decision: reprobuild's hook reconciler journals a hook-set transition before its first write and defines which interrupted states resume and which refuse for the operator, for every repository that uses it (Cardano and Fuel included). `just install-hooks` relies on it rather than recognising states itself.
- Spec files: codetracer-pm `spec/Testing/Cardano-Fuel-Canonical-Prek-Execution.md` item 4 (points to the reconciler); reprobuild-pm hooks spec (the reconciler's journal and resumable/refuse state set); `EVM-Canonical-Managed-Hook-Factory-Transition.md`. Record: d044 F2.
- Drafted wording (reprobuild-pm hooks spec, reconciler): "Before its first write, the reconciler journals the intended transition (old and new hook sets). An interrupted transition found by the next `hooks ensure`, commit or installer run resumes when the journal names it and the on-disk state is one of its recorded intermediate states; any other state refuses by name and points the operator at the journal."

### Q-1047 — Bind source digests (2026-12-17)

- Decision: the Fuel variable-identity map v1 binds the SHA-256 of each source file it names, checked against the recorded sources before use; the source set is the files the map names.
- Spec file: codetracer-pm `spec/Testing/Fuel-Pinned-Variable-Identity-Producer.md`. Record: d044 F15.
- Drafted wording: "Map v1 also binds the SHA-256 of each source file the map names; before use the reader checks each against the recorded sources and refuses a map whose sources differ, even when the bytecode hash matches."

### Q-1048 — A `valuesError` field (2026-12-17)

- Decision: in `ct-print --json`, a step whose values failed to decode carries a `valuesError` field (absent when values decoded); the stderr warning stays. The JSON says what is known (as under Q-1078).
- Spec: the `ct-print --json` public contract in codetracer-trace-format-nim; codetracer-pm `spec/Testing/Known-Test-Failures.md` (`assign` records). Record: d044 F19 (residual).
- Drafted wording: "A JSON step carries `valuesError` (a string naming the decode failure) when its values could not be decoded, and omits it otherwise, so a reader can tell decoded-empty (`values: []`, no `valuesError`) from undecodable."

### Q-1049 — Separate namespace (2026-12-17)

- Decision: logical-context (coroutine) switches get their own record or tag; `ThreadSwitch` and a crossing's `thread_id` carry only OS thread ids, so the two id spaces cannot collide by construction.
- Spec files: codetracer-trace-format-spec `nested-trace-correlation.md` §1.5 items 1-2 (public); codetracer-pm `Mixed-Trace-Lua.md` §2.1 follows it. Record: d052 F1.
- Drafted wording (§1.5): "OS threads and logical contexts (coroutines, fibers) have separate id spaces. `ThreadSwitch` and a crossing's `thread_id` name OS threads only; a switch of logical context is recorded by its own context-switch record carrying the context id and the OS thread it runs on, so a context that moves between OS threads is visible."
