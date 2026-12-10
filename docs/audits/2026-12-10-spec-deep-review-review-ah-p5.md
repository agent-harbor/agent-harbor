# Spec deep review: review-ah-p5, 2026-12-10

<!-- cspell:ignore AMPA AREQ AREQs dedup gitlink serde Slint RustDesk screencast -->

By the session `review-ah-p5`. This review reads specs that are planned or
only partly built, before implementation work starts on them. Reviewed at
`origin/agents` = `85225edc199bd793ca6ec6db4e1463d5612666dd`, cited `@85225edc`.
Before filing, the mirror was re-fetched (tip `e7c6710207`). No reviewed spec
had changed. Of the cited code, only `crates/ah-rest-server/src/dependencies.rs`
had, by one unrelated line, which moves the manifest-loading call that finding 2
cites at line 6817 to line 6818. Every line number here and in the issues is at
`85225edc`.

## Specs reviewed

| Spec                                                       | Lines | Status in the spec                                  | Reviewed |
| ---------------------------------------------------------- | ----- | --------------------------------------------------- | -------- |
| specs/Agent-Messaging-and-Presence-Adapters.md (AMPA v1.1) | 1218  | Draft v1.1; milestones E.1-E.4 marked completed     | in full  |
| specs/UI-Automation-Adapter-Authoring.md                   | 884   | Draft                                               | in full  |
| specs/UI-Actions-On-Session-Files.md                       | 574   | Draft; WebUI side built, server and holder side not | in full  |
| specs/Input-Commands.md                                    | 221   | ☐ Proposed, 2026-11-04                              | in full  |
| specs/TUI-Dashboard-MVP.md                                 | 183   | draft                                               | in full  |

## Method

Light mode, following steps 3-4 of the spec-review improvement loop (a procedure kept
outside this repository) and `ah-lib/guides/Provisional-Issues.md`.

1. **Review.** Two reviewers each read part of the set in full and cross-checked the
   specs it depends on. Feasibility was checked with `rg` over the tip tree. One reviewer
   took AMPA and UI-Automation; the other took UI-Actions, Input-Commands and
   TUI-Dashboard-MVP. Together they produced 20 candidates.
2. **Check.** Two independent checkers re-read the citations of the 13 strongest
   candidates. They had only the claims and citations, not the reviewers' reasoning.
   All 13 were upheld, 9 of them narrowed; none was rejected.
3. **File.** The 6 with the highest reach went in as provisional issues, the cap for this
   part. The other 7 upheld candidates are listed under Deferred. So are the 7 candidates
   that went to no checker.

Nothing was built or run. No whole-history git searches were used. The specs were not
edited.

## Findings filed (provisional)

| #   | Severity | Kind              | Specs                                                                                                  | Finding                                                                                                                                                                                                                                                                                                                                                               | Issue                                                                                                                                                                 |
| --- | -------- | ----------------- | ------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | medium   | contradiction     | TUI-Dashboard-MVP R10, R2; TUI-Dashboard-Test-Scenarios DS-042/099/112; Session-Activity-States NI-OD5 | If a session's event stream drops, R10's fallback (built) marks the running session `Completed`, and its Clear force-terminates the agent. R2's "waiting for input ⇒ Completed" is stale.                                                                                                                                                                             | [issue](../../issues/2026-12-10-the-tui-dashboard-shows-a-session-whose-event-stream-dropped-as-completed-and-its-clear-force-terminates-the-still-running-agent.org) |
| 2   | medium   | divergence        | AMPA §7, §8.5, §11.2; UI-Automation manifests; Executor-Enrollment §6.8                                | The specs write `attention_capability`, attribute constraints and `scope_required` in forms the `ah-ampa-manifest` parser rejects. The fixtures were written in the code's forms, yet the milestone says the parser mirrors the spec "verbatim". A rejected manifest is skipped at boot, so the channel loses its placement constraints.                              | [issue](../../issues/2026-12-10-every-ampa-manifest-example-is-written-in-a-form-the-in-tree-manifest-parser-rejects.org)                                             |
| 3   | medium   | design            | UI-Actions UIA-AREQ7; Agent-Notification-Channel (coalescing)                                          | The `operator.edited` event's `correlation_id` names the catalog directory, and it is published with `append`. A later burst therefore folds into the first entry, and an agent that already read the first is not told.                                                                                                                                              | [issue](../../issues/2026-12-10-a-second-burst-of-operator-edits-on-the-same-catalog-folds-into-the-first-operator-edited-event-so-the-agent-is-not-told.org)         |
| 4   | medium   | contradiction     | UI-Actions UIA-AREQ7, UIA-AREQ8, UIA-AREQ12                                                            | An edit to a finished session whose workspace survives is written and shown "saved", but no later step reads, commits or lands it. AREQ cards in the same situation take the landing path instead. Awaiting decision.                                                                                                                                                 | [issue](../../issues/2026-12-10-an-operator-edit-to-a-finished-sessions-file-shows-saved-but-lands-in-a-workspace-nothing-will-commit.org)                            |
| 5   | medium   | contradiction     | AMPA §5.2, §5.7, §11.7, §12.1; milestone AMPA-v1.1 E.3                                                 | No defined message carries the host's answer to `inbound/human_attention`: the two passages that describe it disagree, both break the method table, and `attention_response_mode` is defined nowhere. E.3 is marked completed with all four of its deliverables unchecked. Awaiting decision.                                                                         | [issue](../../issues/2026-12-10-ampa-defines-no-message-that-carries-the-hosts-answer-to-an-inbound-human-attention-request-though-its-milestone-is-completed.org)    |
| 6   | medium   | design (security) | AMPA §5.2; UI-Automation SDK, §2, §6; Notification-Routing; Browser-Automation                         | The handoff URL an adapter attaches to an attention request gives live control of the bot's logged-in session. It is published without the person-answer protection the browser handoff uses, so it reaches every sink, and anyone there can answer. The bridge and SDK wrapper are built, but nothing outside their tests calls them, so the path is not in use yet. | [issue](../../issues/2026-12-10-an-ampa-attention-request-publishes-the-adapters-handoff-url-to-every-sink-without-the-person-answer-protection.org)                  |

## Deferred (ranked)

### Upheld by a checker, not filed (over the cap)

1. **medium, gap. UI-Actions UIA-AREQ12 and the AREQ ledger.**
   - An AREQ decision applied by a holder session is to be "recorded in the ledger" with
     `landing.via: "session"` (UI-Actions lines 319-331, 563-564).
   - The ledger has no record store and reads git branches only (FM-AREQ41;
     `crates/ah-areq-ledger/src/ledger.rs:8-10`, `writes.rs:6-11`). The card therefore
     reverts to `proposed` in `GET /api/v1/areqs` until the agent commits.
   - The holder lookup reads Manager-created branches only (`GET /api/v1/manager/changes`,
     `review_record.rs:380`). A card held by any other live session falls to the landing
     path.
2. **medium, gap. AMPA and UI-Automation do not settle where a UI-automation adapter and
   its browser run.**
   - AMPA says both "host-spawned stdio child" (line 741) and "placed on an executor"
     (line 506).
   - Placement uses only manifest features (`ah-ampa-placement/src/lib.rs:394`). It cannot
     pin the executor that holds the install's bound browser profile, or the bound Apple ID,
     so an iMessage install can send from the wrong account.
   - AMPA line 714 names `ah browser-profiles add`, which does not exist (the command is
     `create`).
   - Excluded: the missing adapter supervisor, which is
     issues/2026-11-30-no-ampa-host-process-manager-….
3. **medium, contradiction. AMPA's core text contradicts itself.**
   - Prose names `notifications/inbound_message` and `notifications/heartbeat` (lines 52,
     127, 148, 159, 237); the method tables say `inbound/message` and `health/heartbeat`.
     Unknown notifications are dropped silently.
   - O5 (line 150) makes `lifecycle/shutdown_intent` the last message a peer sends; line
     251 lets the peer answer in-flight requests after it.
   - The `schema/v1/` and `conformance/v1/` that §11 and §15 defer to do not exist.
   - About 22 of the 37 §5 methods have no payload.
4. **medium, contradiction. AMPA versioning.**
   - Line 6 puts `1.1` into `protocol_versions`, which lines 203 and 1007 define as `[u32]`
     major versions in preference order, and conformance requires `[1]` (line 1103).
   - §12.3 names manifests per major version, but the examples and the code use
     `ampa-manifest/v1.1`.
5. **medium, gap. UI-Actions UIA-AREQ6 index rebuild.**
   - The spec relies on `ah feature-catalog rebuild-index` and a flock shared with its
     writers; no such command exists in `crates/ah-cli`.
   - The only index generator is TypeScript `generateFeatureIndex(description, features,
sweep)`, and its inputs are not stored beside the feature files. A rebuild from the
     files would drop the Discovery Sweep section that `ah-lib/specs/Feature-Catalog.md`
     requires.
   - `ah agent areq` writes git objects, not the checkout. Listing it as a writer that
     takes the lock is pointless but harmless (low).
6. **low, gap. AMPA §7.2 host MUSTs.**
   - "VM-class (§10)" points to a section that defines no VM sandbox (the class itself is
     defined in Sandbox-Profile-Catalog.md), and `vm_required` is not a §10.3 value.
   - The egress allowlist to "the platform's domains" has no data source.
   - "Tighter" rate limits have no baseline.
   - The 2026-11-30 amendments (§8.4, §9.2, §10.3 line 822, §10.4) were made with an
     agent-filed issue and carry no `Proposed` marker.
7. **low, stale/gap. AREQ status of these specs.**
   - Input-Commands' banner says its FES-AREQs await the developer's confirmation, but
     their headings carry no `[status:…]` tag. The ledger therefore shows them as approved:
     untagged means approved, a rule that exists in code only (`ledger.rs:72-73`, `:86`).
   - An issue relays an operator approval of 2026-11-23 that the spec never records.
   - UI-Actions' UIA-AREQ1-12 name no approver.

### Not sent to a checker (unconfirmed)

8. AMPA §8.3 / UI-Automation §2: the first-time login goes through a screencast or
   RustDesk view.
   - Browser-Automation/README.md lines 251-258 call a viewport-only screencast
     insufficient for a full login.
   - "No session spawns yet" (UI-Automation line 217) contradicts AMPA line 632.
   - No install has a "Ready" state.
9. AMPA inbound dedup keys on a bare `delivery_id` in a table with no tenant or install
   column.
   - Sources: genesis migration line 229; `ah-bot-manager/src/webhook_deliveries.rs:68`;
     email uses the bare `Message-ID`, `ah-rest-server/src/email_inbound.rs:1167-1171`.
   - So one email CC'd to two installs is dispatched once.
   - This may be in use today; it is the best candidate for the next round.
10. UI-Automation requires `ah-ampa-ui-adapter-sdk` "no roll-your-own AMPA stream
    handling", but the crate has no stream layer.
    - It publishes into a host notification router with an org the adapter chooses.
    - `ah-ampa-sdk` and `ah-adapter-sdk` do not exist, yet the Mastodon milestone depends
      on them.
11. UI-Actions error codes.
    - `409 outcome_unknown` (Executor-Enrollment §6.9) is not in UI-Actions' error table,
      and EE §6.9 has no `file_action` row.
    - The WebUI maps every 409 to a conflict.
    - Three names for "holder unreachable": `executor_unavailable`, `origin_unreachable`,
      `executor_unreachable`.
    - A timeout is shown as "Nothing was changed".
12. TUI-Dashboard-MVP R4 has Agent Harbor pick default models.
    - This conflicts with Model-Selection.md line 18 (and with `view_model/arena.rs:47-49`).
    - The plan file the spec names, `TUI-Dashboard-UX.plan.org`, does not exist.
    - R1 and R6 have no testable criteria.
13. Input-Commands surfaces.
    - `/` is already taken in the WebUI composer and the TUI, but decision D1 asks only
      about the launcher.
    - `interactive_html` is a channel capability, not a front-end descriptor field, and
      the Slint launcher cannot render HTML results.
    - The provider's stdin/stdout protocol is undefined.
14. UI-Actions AREQ card format (`#{2,6} <ID>:`, a reason "under" the card, a
    normalization rule) disagrees with `ah-areq-ledger`'s `card.rs` and `card_edit.rs`,
    which already implement the format.

## Not checked

- The parser rejection (finding 2) was inferred from serde attributes, required fields and
  fixtures. The parser was not run.
- The `platform/` submodule (gitlink, not checked out) was not searched for a hosted AMPA
  host by the review. A later check of its pinned commit `863cec96bb` found no AMPA host
  and no caller of `ampa_request_human_attention` or the UI adapter SDK, so finding 6's
  path is not live there either.
- Whether each kind of holder keeps a finished session's workspace, and for how long
  (finding 4 relies on the spec's statement that it can).
- The live status code of `POST /api/v1/sessions/{id}/file-actions` on today's server.
- Interactive-Login-Requests.md and Sensitive-Data-Sources.md were not read in full.
- Authorship of the unmarked 2026-11-30 AMPA amendments (whole-history search was out of
  scope). That point rests on the issue record and one `git diff a667d8cb1e..85225edc` of
  the spec.
