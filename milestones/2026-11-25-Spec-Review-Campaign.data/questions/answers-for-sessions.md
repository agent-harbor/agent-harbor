<!-- cspell:ignore runquota CTFS dinit ctfs Ungate ungate reactivations gset GDAP ENISA's ENISA enisa EDPB Bitwarden Bitwarden's Zitadel's unreplayable uncacheable snda signups runquota's RQSP replayability rebalances querypressure PARTUUID onprem memwrites liburing Kleppmann empting dpas clawback authorises anonymization agetty -->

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
