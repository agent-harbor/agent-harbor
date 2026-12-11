# Spec deep review: review-ah-p3 (Local-State, Browser-Session-Migration, Manager context and inbound specs), 2026-12-10

Session `review-ah-p3`. Reviewed at `origin/agents` = `85225edc199bd793ca6ec6db4e1463d5612666dd`
(cited `@85225edc19` below). Re-checked at `origin/agents` = `e7c6710207` before filing. None of the ten
reviewed specs had changed there. Of the cited sibling specs and code, `specs/Daemon-Hot-Upgrades.md` had
gained seven lines (a paragraph on hub replicas) above two cited passages, and
`crates/ah-cli/src/daemon/runtime.rs` had changed below the lines cited. The quoted text was unchanged in
both. The issue records cite lines at `e7c6710207`. In all, 46 files had changed between the two commits,
none of the others cited here.

Method: `rg` and reading over the tip tree only. Nothing was built or run. Two finder sub-agents read
the ten specs and their siblings, and produced 21 candidates: 11 for the Local-State and
Browser-Session-Migration cluster (A) and 10 for the Manager-context and inbound cluster (B). The first
session's checkers stopped on a usage limit before giving any verdict. This session re-ran the check with
two fresh readers, one per cluster, as `ah-lib/guides/Provisional-Issues.md` § "Check it before you file
it" asks. Because of the cap of 6 issues, they covered the 10 candidates graded critical or high. Each
reader got the cited text and the bar of that guide, but not the finder's reasoning beyond the claim. It
checked the quotes and searched for reconciling text.

Before filing, duplicates were searched for in `issues/` at both tips and in the audit manager's claim
ledger (`audit-claim check`). None were found. Five findings are defects of planned specs with no
implemented behaviour to test. Finding 4 is about shipped code (the Manager seed reader), and a test could
be written for it today, but which statement governs is the operator's choice. So each is filed
`provisional (awaiting decision)` with a `* Decision needed` section. No spec was edited.

## Specs reviewed

| Spec                               | Size | Result                                                    |
| ---------------------------------- | ---- | --------------------------------------------------------- |
| specs/Local-State-Classes.md       | 10K  | findings 1, 2, 3, 5; deferred D2, D7                      |
| specs/Local-State-Isolation.md     | 33K  | findings 2, 3 (DBISO-AREQ5, -AREQ17); deferred D2, D6, D7 |
| specs/Local-State-Messages.md      | 8K   | findings 1, 3, 5; deferred D3, D8                         |
| specs/Local-State-Recovery.md      | 13K  | findings 1, 2, 3, 5; deferred D3, D5, D8                  |
| specs/Browser-Session-Migration.md | 22K  | deferred D6, D9                                           |
| specs/Workspace-Feed.md            | 13K  | deferred D10, D11                                         |
| specs/Agent-Memory.md              | 14K  | deferred D4, D12                                          |
| specs/Spec-Index-Agent.md          | 19K  | finding 4; deferred D11, D13                              |
| specs/Agent-Prompt-Parity.md       | 23K  | deferred D14                                              |
| specs/Inbound-Agent-Policies.md    | 14K  | finding 6; deferred D1, D15                               |

The finders also read the following, for contradictions and feasibility: Local-State-Channels.md,
CLI/db.md, Database-Promotion-Gates.md, Daemon-Hot-Upgrades.md, Encrypted-Chat-History-Database.md,
Credential-Automation.md, Agent-Browsers/Agent-Browser-Profiles.md, Workspaces.md, Manager-Agent.md,
Manager-Agent-Invocations.md, External-Conversation-Routing.md, Execution-Profiles.md,
Organizational-Context.md, Organizations-and-Teams.md, Sandbox-Profiles.md, Persistent-Agents.md,
3rd-Party-Agents/Prompt-Caching.md, Agent-Question-Automation.md, the DBISO, Inbound-Agent-Policies and
Fleet-and-Campaign-Manager milestone files, and `crates/` (ah-local-db, ah-cli, ah-server,
ah-manager-agent, ah-rest-server, ah-semantic-index, ah-notification-routing).

## Findings filed (6)

| #   | Severity | Kind          | Specs                                                                                                       | Issue                                                                                                                                                                                                                                                                                         |
| --- | -------- | ------------- | ----------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | high     | gap           | Local-State-Classes, -Recovery, -Messages; CLI/db.md vs Encrypted-Chat-History-Database (SDS3)              | [the Local-State reset, repair and import procedures ignore the SQLCipher key that encrypts daemon.sqlite](../../issues/2026-12-10-the-local-state-reset-repair-and-import-procedures-ignore-the-sqlcipher-key-that-encrypts-daemon-sqlite.org)                                               |
| 2   | medium   | contradiction | Local-State-Recovery § The move-aside procedure vs Local-State-Classes `absent`, DBISO-AREQ5                | [a store path emptied by a failed move-aside classifies absent, so the next open creates an empty store](../../issues/2026-12-10-a-store-path-emptied-by-a-failed-move-aside-classifies-absent-so-the-next-open-creates-an-empty-store.org)                                                   |
| 3   | medium   | gap           | Local-State-Recovery § The lineage reset, Local-State-Classes, -Messages, Daemon-Hot-Upgrades               | [nothing retries a deferred lineage reset of daemon.sqlite while the daemon runs](../../issues/2026-12-10-nothing-retries-a-deferred-lineage-reset-of-daemon-sqlite-while-the-daemon-runs.org)                                                                                                |
| 4   | high     | contradiction | Workspaces.md vs Spec-Index-Agent § Workspace Index, Manager-Agent FM-AREQ22 / § The seed, `seed_source.rs` | [Workspaces.md calls git-ignoring .ah/ safe, but the Manager seed reads its journal, index and Behavior Files only from git](../../issues/2026-12-10-workspaces-md-calls-git-ignoring-ah-safe-but-the-manager-seed-reads-its-journal-index-and-behavior-files-only-from-git.org)              |
| 5   | medium   | contradiction | Local-State-Recovery § Repair, -Messages § Reset deferred vs Local-State-Channels ownership, CLI/db.md      | [the Local-State specs both advise and refuse a dev build's ah db repair of an unstamped store reached through an override](../../issues/2026-12-10-the-local-state-specs-both-advise-and-refuse-a-dev-builds-ah-db-repair-of-an-unstamped-store-reached-through-an-override.org)             |
| 6   | medium   | contradiction | Inbound-Agent-Policies vs External-Conversation-Routing (WA5), Execution-Profiles, Voice-Apps               | [Inbound-Agent-Policies sets launch posture with its own template and clamp beside the channel's execution profile and admission](../../issues/2026-12-10-inbound-agent-policies-sets-launch-posture-with-its-own-template-and-clamp-beside-the-channels-execution-profile-and-admission.org) |

Check precision: 10 candidates checked. All 10 were upheld, each with corrections, and none was rejected.
The corrections were these:

- 7 severities were lowered (A1 critical to high; high to medium for A3, A5, A6, B2, B3, B4).
- 3 sub-claims were dropped: the notification-routing hole (A2), "the daemon opens the file once" (A4), and the simulator divergence (B3).
- 2 triggers were narrowed (B1 to the daemon fresh-spawn path; A3 to hosts where nothing hands over).
- 1 line range was corrected (Database-Promotion-Gates 128-130).

All 6 filed issues await a decision by the spec owner or the operator.

The review of this change before landing made these further changes:

- Severity lowered from high to medium for findings 2 and 3. Their code is planned, and the only `high`
  criterion of the guide's severity table that a planned path can meet is a specification that cannot be
  implemented as written. Finding 2 needs a failure in step 4, an unusual path that only finding 1 makes
  routine, and finding 1 is rated in its own record. Finding 3 is an outage until a restart, with no data
  lost. Findings 1 and 4 stay high: finding 1 because the reset as written cannot import an encrypted
  original on any release build, finding 4 because its code is shipped.
- `:class: security` was added to findings 1 and 6. Neither is live, since neither procedure is
  implemented, so both are filed in full. As written, finding 1's creation step leaves `daemon.sqlite`
  plaintext at rest for good, and finding 6's policy clamp sits off the path that launches inbound
  sessions, so a credential or sandbox narrowing can be missed. The other four are not security: they
  concern the availability and integrity of local state, and Manager context that grants no permission.

## Deferred, ranked

D1 to D4 were upheld by the check but are over the cap of 6. D5 to D15 were not checked: they are
unconfirmed, and they are listed by the finder's severity, most severe first. Each entry gives enough to
re-check it at the tip.

### Confirmed, not filed (cap)

- **D1 (B3), medium, gap.** The match model of Inbound-Agent-Policies cannot express the exclusions in its
  built-in policies, and it leaves ties undefined.
  - `binding_state` is one value with no project binding (Inbound-Agent-Policies.md:78, 150). So no single
    row can express `trusted-task` ("bound sender with `task.create` in a bound room/project", :115-116)
    together with the exclusion of a bound `task.create` holder outside a bound room.
  - `grant_tier` is the "highest matching org-context request category" (:79), but Organizational-Context
    defines no ranking. Its one stated relation is explicitly not an implication (:205-206), and grants
    are per project (:219).
  - Specificity ties at the default `priority 0` (:125-129, 153) have no winner, and nothing says whether a
    higher or a lower priority wins.
  - `quarantine` is the no-match fallback (:120-121). A channel-wide operator policy (for example
    `channel_type = email`) therefore silently outranks it for unbound senders.
  - Checker's corrections: the kind is gap, not undefined-term; the simulator sub-claim was dropped (M3's
    `inbound_policy_webui_crud_and_simulate` ties it to the live pipeline); the negation sub-claim was
    softened.
- **D2 (A6), medium, contradiction.** Local-State-Classes opens an `ahead` store read-write because "every
  promotion" proves release migrations backward compatible (Local-State-Classes.md:79-81).
  - Releases cut from `agents` during the interim are proven by no gate: Database-Promotion-Gates.md:106-108
    (rule 6) and 394-395.
  - The interim flatten rule covers only history rewrites (:128-130), not an incompatible addition.
  - DBISO-AREQ8 promises that a rollback or a lagging image works (Local-State-Isolation.md:244-246).
  - The M9 rollback test (DBISO milestones:508) uses only a compatible migration.
  - The choice is the operator's: extend the interim rule, record gate provenance, or narrow DBISO-AREQ8.
- **D3 (A3), medium, contradiction.** The handshake refuses any same-channel daemon whose genesis is
  missing or different, and only a daemon with no channel fields is stopped and replaced
  (Local-State-Channels.md:380-388).
  - M1-era daemons report channel and checkout but no genesis (`crates/ah-server/src/pidfile.rs:75-85`).
  - Recovery says a release CLI stops "the usual holder", and that "no operator action is needed"
    (Local-State-Recovery.md:137-149).
  - Both statements are wrong wherever nothing hands the daemon over, including a failed hand-over, which
    Local-State-Channels.md:216 lists as an open defect.
  - Checker's corrections: the trigger is narrowed to those hosts; the installer list was dropped; the
    `ah daemon stop` advice at Recovery:133 and Messages:78 is acknowledged.
- **D4 (B4), medium, contradiction.** Agent-Memory's `expertise.md` is one line per domain for "the user"
  (Agent-Memory.md:45, 97, 100).
  - FM-AREQ50 ranks two people with it: "shows them more expert" (Manager-Agent.md:946-950).
  - The distiller knows the message's author but reads one path (Manager-Agent-Invocations.md:382, 390).
  - Shipped prompts already apply the rule (`ah-lib/agents/Manager-Agent.md:200-205`;
    `Distill-Operator-Message.md:35-37`).
  - The harm is bounded: policy approvals are marked and reviewable (Manager-Agent.md:865-870).
  - Checker's corrections: `preferences.md` was dropped. The "a user's edit has no mark" sub-claim
    (Agent-Memory.md:116-120) was split out as a low correction for that document.

### Unconfirmed (not checked)

- **D5 (A7), medium.** The import merge rule cannot be both key-preserving and idempotent for tables keyed
  by local autoincrement ids.
  - The rule: Local-State-Recovery.md:228-230 and CLI/db.md:105-106.
  - There are 24 `AUTOINCREMENT` tables, for example `events` (`crates/ah-local-db/migrations/20260921000001_genesis.up.sql:547-548`).
  - Importing a moved-aside store into a live one either drops rows whose ids collide or, on a repeated
    import, duplicates them.
- **D6 (A8), medium.** Managed browser profiles (`agent-browser-profiles/`, Agent-Browser-Profiles.md:19),
  which Browser-Session-Migration writes (:193, 237-240), lie outside every channel root
  (Local-State-Channels.md:287-297, 329).
  - A dev build therefore overwrites the release build's sessions, despite DBISO-AREQ2
    (Local-State-Isolation.md:162-164).
  - The M9 byte-identity oracle (milestones:483) cannot see it.
- **D7 (A10), medium.** A sharing dev build can never classify a release store `current`, `behind` or
  `ahead`.
  - The release stamp has an empty checkout (Local-State-Classes.md:29), and the sharing exception covers
    only the channel (:55, 58).
  - So `AH_SHARE_RELEASE_STATE` opens nothing, and the pending-version refusal that DBISO-AREQ3 and the
    M3/M9 tests expect cannot be produced (Local-State-Isolation.md:178-180; milestones:263, 483-484).
- **D8 (A11), medium.** "The daemon handshake" is asked to carry each store's class and a print-once
  reset notice with an acknowledgment (Local-State-Classes.md:108-109; Recovery:125-128;
  Messages:55-56).
  - It is defined only as three identity fields (Local-State-Channels.md:381-383), and it is built as a
    PID-file comparison (`crates/ah-server/src/client.rs:703`).
  - The notice can be consumed by a non-interactive process, against DBISO-AREQ17's "on the terminal".
- **D9 (A9), medium.** Browser-Session-Migration replaces the developer-confirmed vault `SessionBundle`
  (CRED-AREQ2/9, Credential-Automation.md:53, 69-70, 160) with a cookies-only profile object "M21
  settled" (Browser-Session-Migration.md:198, 207), with no approver named.
  - It describes that object as both carrying and not carrying `localStorage`/IndexedDB (:126-127, 241
    vs :206).
  - The built `BrowserProfileVaultPayload` has cookies only (`crates/ah-cli/src/credentials/vault_bridge.rs:1653-1661`).
  - Related, already filed for the hard-credential spec:
    `issues/2026-12-10-the-hard-credential-spec-lists-shipped-browser-import-as-planned-and-names-a-browser-session-vault-object-it-also-says-does-not-exist.org`.
    That issue attributes the decision to M20. Re-check which milestone recorded it before filing.
- **D10 (B5), medium.** Workspace-Feed's delivery contract ties delivery to the persistent-agent lifecycle
  (Workspace-Feed.md:69-71, 198).
  - That lifecycle means a long-lived Manager session, which FM-AREQ25 retired (Manager-Agent.md:312-313,
    3336-3338).
  - "At most once per cache lifetime" batching (Workspace-Feed.md:205-208) leaves a sliding cache cold
    (Prompt-Caching.md:120-121).
  - Immediacy is defined by kind only (:208-209), while the trigger table is per role
    (Manager-Agent.md:3321-3329).
- **D11 (B6), medium.** The Workspace Index has two definitions:
  - per-spec paragraphs regenerated by `bootstrap-index` (Spec-Index-Agent.md:97-99, 108);
  - one line per spec, incrementally maintained (Manager-Agent.md:1679-1683; Glossary.md:376).

  It also has no size bound, although it sits in every seed. The estimate is about 50k tokens for this
  repository, against `manager-max-tokens-in-fork` of 60000 (Manager-Agent.md:336-338). Its name is also
  shared with the WSIX daemon index (Workspace-Index.md:2; Workspace-Feed.md:225-226).

- **D12 (B7), medium.** Memory that agents write at session end (Agent-Memory.md:190) never reaches the
  workspace root's `.ah/memory/` under isolated working copies.
  - Isolated copies are the default (FS-Snapshots-Overview.md:282-283; Sandbox-Profiles.md:175-176), and
    the hosted sync excludes such sessions (Hosted-Tenant-Isolation.md:1307-1308).
  - A multi-repo workspace-root `.ah/memory/` is outside every per-repository Semantic Index
    (Workspaces.md:261; `crates/ah-semantic-index/src/scanner.rs:83-87`).
  - Overlaps finding 4 on ignored `.ah/`.
- **D13 (B8), medium.** Four documents give four rules for whether the Manager calls `ah spec ask` and who
  fills `{{RELEVANT_CONTEXT}}`:
  - Spec-Index-Agent.md:12 vs :272-275, 323;
  - Enabled-Practices.md:507-509;
  - Manager-Agent-Invocations.md:486-490;
  - `ah-lib/agents/manager/New-Task-Triage.md:26, 31`.

  The code fills the slot with nothing (`crates/ah-manager-agent/src/decision/prompt.rs:414`).

- **D14 (B9), medium.** Agent-Prompt-Parity's "carried to the server" ✓ (Agent-Prompt-Parity.md:41) is
  narrower than the approved AQA-AREQ4 (Agent-Question-Automation.md:780, 796-798).
  - Its evidence rows count gaps that its own test does not require (:116-118, 181-187).
  - Its WebUI column is measured "before this change" (:76-78).
  - It settles the footer-key representation by default from an out-of-repo question file (:223-224).
- **D15 (B10), medium.** The inbound-policy data model has these problems:
  - It keeps one mutable row per policy, so the template of an old version is lost
    (Inbound-Agent-Policies.md:129-131, 156, 160, 225).
  - It has no disabled state.
  - It references a `tenants` table that does not exist (`orgs`, genesis migration :69).
  - It uses a TEXT foreign key to the `bigserial` key of `chat_org_installs`.
  - It is not registered for forced row-level security (Hosted-Tenant-Isolation.md:13-14).
  - It names two change authorities: `org.change` (:133) vs an "org-admin role" (:243-244) that REST RBAC
    does not have (REST-Service/API.md:824).

### Proposed corrections below the bar (for the document owners)

- Agent-Memory.md:116-120: a line that a user set carries no mark that an agent can see, so "an edit by the
  user is final" cannot be checked against "the latest evidence wins". Add a provenance mark.
- Local-State-Classes / -Isolation: a fresh `daemon.sqlite` whose only tables are the
  notification-routing ones is `unrecognized` (Local-State-Isolation.md:420). Check whether a CLI browser
  handoff can create one before the daemon runs (`crates/ah-cli/src/browser_handoff.rs:685-686`). If it
  can, that is a separate finding.

## Not checked

- The 11 unconfirmed candidates above (D5 to D15) were not given to an independent reader, because the
  cap of 6 was already met from the checked set.
- Packaging and installer hand-over behaviour (D3): this checkout has no packaging sources.
- Nothing was built or run. No keyed-database behaviour, Manager seed or inbound dispatch was exercised.
  Every finding was inferred from text and code.
- The repositories that the specs name outside agent-harbor were not mirrored. No finding depended on
  them.
