# Cross-repo consistency review: Agent Harbor ↔ CodeTracer (review-xc-ah-ct), 2026-12-10

<!-- cspell:ignore Omnibox unsignalled codetracers deepreview -->

This review was run by the session `review-xc-ah-ct` at cloud-mgr's direction.
It reads documents from both products that describe the same interface from
opposite sides, and lists where the two descriptions disagree. The same ledger is in both repositories:

- agent-harbor `docs/audits/2026-12-10-consistency-review-xc-ah-ct.md`
- codetracer-pm `Measurements/2026-12-10-consistency-review-xc-ah-ct.md`

## Method

- **Read at:** agent-harbor `agents` = `85225edc199bd793ca6ec6db4e1463d5612666dd`
  (cited `@85225edc`), and codetracer-pm `latest` =
  `6ff9afac150e381d75968c9f5480d3a13501dde6` (cited `@6ff9afac`).
- **Code read for feasibility only:**
  - codetracer `agents` @ `67e14451a8d2`;
  - the libraries that codetracer's `flake.lock` pins: nim-agent-harbor @ `10de866f`
    and nim-agents-isonim-viewmodels @ `c0b52730`.
- **Re-checked before filing:** agent-harbor `e7c67102079b` and codetracer-pm
  `b5e7c9af1f1c`. No cited spec or code path had changed, and no matching issue had
  landed.
- **How it was done:** reading and `rg` over each tip's tree. Nothing was built or
  run.
- **Checking:** every finding was checked by a second, independent reader that had
  not seen the finder's reasoning. Only findings it upheld were filed, with its
  corrections applied.
- **De-duplication:** both `issues/` trees were searched, and audit-mgr's
  `audit-claim` ledger was checked (area `review-xc-ah-ct`).

## Document pairs checked

| CodeTracer side (codetracer-pm)                                                                                                         | Agent Harbor side (agent-harbor)                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| --------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `spec/GUI/Agent-Harbor-Front-End.md`: connecting, credentials, D92, session list, tabs, driving, Next/Prev, inbox group, unread servers | `specs/REST-Service/API.md`: List Sessions, Stop / Cancel, Interrupt, Inbox, the inbox stream, inbox cursors and Fast Next/Prev, Logs and Events (resume), the lifecycle feed, Authentication. Also `specs/Inbox-Prioritization.md` (fleet merge, auto-switch FES-AREQ7, CLI and Streaming), `specs/Auto-Daemonization.md` (PID file), `specs/Self-Hosted-Fleet.md`, `specs/CLI/inbox.md`, `specs/Glossary.md`, `specs/UI-Introspection-and-Steering-Broker.md` (FES-AREQ6) |
| `spec/GUI/2026-11-30-Agent-Harbor-Session-Driving-Gap-Analysis.md`                                                                      | `specs/REST-Service/API.md` (prompt, feedback, permissions, interrupt, pause/resume, cursors)                                                                                                                                                                                                                                                                                                                                                                               |
| `spec/GUI/Commands-And-Omnibox.md`: result commands, search providers, agent composer                                                   | `specs/Input-Commands.md`, `specs/Slint-Tier1-Launcher-PRD.md`, `specs/Extensions.md`, and API.md (autocomplete, chat)                                                                                                                                                                                                                                                                                                                                                      |
| `spec/DeepReview/Agentic-Coding-Integration.md`: ACI-AREQ3, §4.4, §6.6-§6.8, §7, §8.1; plus `spec/DeepReview/CLI-Reference.md`          | `specs/Session-Routing.md`; API.md (Create Task, task-level controls, event history, manager conversations); `specs/Session-Activity-States.md`, `specs/Executor-Enrollment.md`, `specs/Agent-Notification-Channel.md`, `specs/Agent-Session-Supervision.md`                                                                                                                                                                                                                |
| `spec/Planned-Features/CodeTracer-Scoped-Credentials.md`: §2.9, §2.10, §8.1, §8.4, §9                                                   | `specs/Negotiated-Access-Standard.md`. No Agent Harbor-side vocabulary registry exists, and no disagreement was found                                                                                                                                                                                                                                                                                                                                                       |

## Findings filed (5; the cap is 6)

| #   | Severity | Mismatch                                                                                                                                                                                                                                                                                                                                                                                                                 | Should change                                        | Issue(s)                                                                                                                                                                                                                                                                                                                  |
| --- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A   | medium   | §6.8 says the key is "sent as X-API-Key", and the worktree runtime's Stop and evidence read do send it so. Agent Harbor reads only `Authorization: ApiKey` / `Bearer`. Against a server that requires a key, Stop answers 401 while the agent keeps running, and DeepReview never opens. A hosted Agent Harbor accepts no ApiKey at all. **Authentication: reported to audit-mgr.** It fails closed; nothing is exposed. | codetracer-pm (spec) and codetracer (code)           | codetracer-pm `issues/2026-12-10-the-worktree-runtimes-stop-and-evidence-read-send-the-agent-harbor-key-as-x-api-key-which-agent-harbor-does-not-read.md`                                                                                                                                                                 |
| B   | medium   | CodeTracer reads only the local daemon, and walks the `default` cursor as "the one walk … across devices", reconciled through the inbox stream. The daemon's stream covers only its own items, and its cursors live in its own store, so fleet changes go unsignalled and the walk splits between servers.                                                                                                               | agent-harbor first; codetracer-pm qualifies its text | agent-harbor `issues/2026-12-10-a-daemons-inbox-stream-and-default-cursor-cover-only-the-daemon-so-a-front-end-on-the-daemon-misses-fleet-changes-and-walks-its-own-cursor.org`; codetracer-pm `issues/2026-12-10-codetracers-inbox-walk-assumes-the-local-daemon-shares-the-default-cursor-and-stream-across-devices.md` |
| C   | medium   | API.md:2997 maps `DELETE /api/v1/tasks/{id}` onto the session `DELETE`, which deletes the session from every channel. The code, the rest of that section, Agent Harbor's own test and CodeTracer's Stop (§6.8, "the session then reads as cancelled") all keep the session as `cancelled`.                                                                                                                               | agent-harbor (API.md, Executor-Enrollment.md)        | agent-harbor `issues/2026-12-10-api-md-says-deleting-a-task-deletes-its-sessions-but-the-task-route-cancels-them-and-keeps-them.org`                                                                                                                                                                                      |
| D   | medium   | `ct agent evidence`, `end-of-turn` and `review collect` take the session from `CODETRACER_AGENT_*`, which "the agent's harness already set". Agent Harbor, the §6.8 harness, sets only `AH_SESSION_ID`. The launch prompt works around this with an unspecified `--session <tab id>`. The hook path and the RV-6 session reference fail.                                                                                 | codetracer-pm (and optionally codetracer code)       | codetracer-pm `issues/2026-12-10-the-deepreview-handoff-says-the-agent-harness-sets-codetracer-agent-session-id-but-agent-harbor-sets-no-such-variable.md`                                                                                                                                                                |
| E   | low      | Session-Routing.md says a composer's prompt reaches the hub "as the user typed". CodeTracer's ACI-AREQ3 router may cite on-screen context in what it passes on. Agent Harbor's rule 5 ("a composer asks the user") has no wire form on the manager route. The CodeTracer-specific text also breaks specs/AGENTS.md:80.                                                                                                   | agent-harbor                                         | agent-harbor `issues/2026-12-10-session-routing-says-a-composers-prompt-reaches-the-hub-as-typed-and-a-composer-asks-the-user-but-no-route-carries-either.org`                                                                                                                                                            |

## Deferred (ranked)

1. **The launcher's capabilities "through the protocol"** (low). Confirmed by the
   checker.
   - codetracer-pm `spec/GUI/Commands-And-Omnibox.md:345-350@6ff9afac` says the Agent
     Harbor launcher's launch forms (coding task, web chat) and sigil completions
     reach the omnibox "through the protocol rather than by copying".
   - Agent Harbor's Input-Commands protocol carries only input commands
     (`specs/Input-Commands.md:72-78`, `:203-208`, `:214` D1). The launcher's
     sigils are "specific to the launcher" (`specs/Slint-Tier1-Launcher-PRD.md:348`).
   - codetracer-pm should change. Both sides are ☐.
2. **Script trust in rich results** (low). Confirmed by the checker.
   - codetracer-pm `Commands-And-Omnibox.md:319-320` runs "no scripts unless the
     command's source is trusted".
   - Agent Harbor's discovery carries only `source: builtin | extension:<id>`
     (`Input-Commands.md:98`, `:156-163`), and no Extension trust is defined
     (`Extensions.md:217-222`; `GET /api/v1/extensions` has no trust field).
   - agent-harbor should define the trust notion or state that scripts are stripped.
3. **Turn ends never complete a session** (not checked).
   - Agent Harbor never marks a session `completed` at a turn end
     (`specs/Agent-Session-Supervision.md:1324-1328`, SS-11).
   - codetracer-pm `Agentic-Coding-Integration.md:587` offers **Open DeepReview** on
     "the completed agent session". A §6.8 worktree session therefore never qualifies.
   - Agent Harbor lists checking CodeTracer for this as an open consumer task
     (`milestones/Agent-Session-Supervision.milestones.org:1751`).
4. **CodeTracer's interim re-read of the session stream is stale** (low, not checked).
   - `Agent-Harbor-Front-End.md:280-282` re-reads a session from its start "until
     Agent Harbor's session stream can be resumed after the last event read".
   - API.md § Logs and Events (`:4603-4613@85225edc`) now specifies resume by
     `Last-Event-ID` / `?after=` with no gap and no duplicate.
   - codetracer-pm can drop the interim.
5. **The gap analysis is out of date against Agent Harbor** (low; it is an analysis
   dated 2026-11-30, not a spec).
   - Its "Interrupt the current turn: **none**" and "Inbox cursors … **Not mounted**"
     (`2026-11-30-Agent-Harbor-Session-Driving-Gap-Analysis.md:225-226`, G6 at `:290`, G9) no
     longer hold.
   - API.md now proposes `POST /api/v1/sessions/{id}/interrupt` (`:2118-2170`).
   - `server.rs:2531-2539@85225edc` mounts the cursor routes.
   - Conversely, Agent Harbor's own cursor section still says "not landed"
     (`API.md:3840-3842`).
6. **Field name in §6.8** (low).
   - "(its acpBinary)" (`Agentic-Coding-Integration.md:1072`) is not an Agent Harbor
     field.
   - The request uses `acpStdioLaunchCommand {binary, args}` (`API.md:1152-1161`).
7. **The status of the same developer statement differs** (low).
   - OMNI-AREQ1-5 are authoritative in codetracer-pm (`Commands-And-Omnibox.md:5-36`).
   - The same 2026-11-04 statement is "☐ Proposed" in `specs/Input-Commands.md:9-12`,
     with D1 and D2 open.

## Outside this pass's scope, forwarded

- **A security lead internal to CodeTracer was reported to audit-mgr. It is not filed
  or described here.**
- A related CodeTracer record (codetracer-pm, area ct-cli-gui), not a duplicate.

## Could not check

- **metacraft-pm's scoped-credentials registry spec** (not in scope). The CodeTracer
  vocabulary entry's schema, refusal fields and broker were not compared against it.
- **Runtime behaviour.** Nothing was run, so every issue is `provisional`.
- **Third-repository issues** cited by the documents (for example nim-agent-harbor's
  2026-10-01 header issue) were not opened.
- **API.md.** Only the sections CodeTracer relies on were read, not the full
  12,000 lines.
