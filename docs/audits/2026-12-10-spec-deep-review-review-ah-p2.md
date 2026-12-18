# Spec deep review: review-ah-p2 (voice input, eye tracking, phone PWA), 2026-12-10

<!-- cspell:ignore пансион mishearings WebAPK visionOS unresolvable grepped rechecked -->

Session `review-ah-p2@audit-mgr`. Reviewed at `origin/agents` =
`85225edc199bd793ca6ec6db4e1463d5612666dd` (cited `@85225edc199b`). Before filing, the
reviewed specs and cited code were rechecked at `e7c67102079b`: none had changed. Method:
[`ah-lib/guides/Provisional-Issues.md`](../../ah-lib/guides/Provisional-Issues.md) § "Check it
before you file it", in light mode. Two finder sub-agents read the specs and the specs and code
they depend on. Two independent readers re-read every cited quote at the tip, without the
finders' reasoning, and kept, corrected or rejected each finding. Only `rg` over the tip tree
and `git show`/`git grep` at the tip were used; nothing was built or run. De-duplicated against `issues/` and the audit-claim ledger (area
`review-review-ah-p2`). No spec was edited.

## Specs reviewed

A finding that involves several specs is listed under each of them.

| Spec                             | Front matter                                 | Filed (numbers below) | Deferred (ids below) |
| -------------------------------- | -------------------------------------------- | --------------------- | -------------------- |
| specs/Voice-Activation.md        | Draft                                        | 3, 5, 6               | V10, V4, V5, V9      |
| specs/Voice-Apps.md              | Draft                                        | 3, 4, 5               | V3, V5, V9, V7, V8   |
| specs/Voice-Transcription.md     | Draft                                        | 4                     | V10, P6              |
| specs/Voice-Dictation-Intents.md | Draft                                        | 6                     | V4, P9               |
| specs/Voice-Read-Back.md         | Draft                                        | 5                     | V4                   |
| specs/Eye-Tracking.md            | Draft                                        | none                  | P6, P4, P5, P7, P9   |
| specs/Phone-PWA.md               | Draft (parts approved; PHN-M1/M2/M4 shipped) | 1, 2, 3               | P4, P8, P10          |

The independent readers upheld all 20 candidates, 11 of them with corrections (narrowed
triggers, moved cites, lower severity). Six are filed (the per-audit cap); the other 14 are deferred, ranked below.

Four filed records carry `:class: security`: 3, 4, 5 and 6. Records 4 and 5 describe planned
behaviour that no code implements yet. Records 3 and 6 describe built code on the user's own
devices (the Android terminal app, and the desktop launcher's always-on path, which is off by
default). None describes a hosted server or a credential path. Records 2, 3, 4 and 5
wait on an operator decision (`* Decision needed`).

## Filed (provisional)

1. **high, mistake.** [A retract push shows no notification, so WebKit revokes the phone's push
   subscription](../../issues/2026-12-10-a-retract-push-shows-no-notification-so-webkit-revokes-the-phones-push-subscription.org).
   Phone-PWA § Push, Notification-Routing § Retraction; `webui/app/pwa/sw.js`. Built.
2. **medium, contradiction.** [On a single-user daemon the PWA files its push subscription under
   operator, while calls address local-user](../../issues/2026-12-10-on-a-single-user-daemon-the-pwa-files-its-push-subscription-under-operator-while-calls-address-local-user.org).
   Both rules approved (2026-12-03 vs 2026-12-02); both built. Awaits a decision on the id.
3. **medium, contradiction.** [The Android terminal listens with its screen off and no listening
   indicator](../../issues/2026-12-10-the-android-terminal-listens-with-its-screen-off-and-no-listening-indicator-which-voice-apps-forbids.org).
   Phone-PWA screen-off rule vs Voice-Apps / Voice-Activation indicator rule; `apps/android-terminal`.
   Built; captured audio is discarded today. Security/privacy class; awaits a decision.
4. **medium, contradiction.** [A child voice-app session's speech reaches the hosted correction
   model and the on-disk correction log](../../issues/2026-12-10-a-child-voice-app-sessions-speech-reaches-the-hosted-correction-model-and-the-on-disk-correction-log.org).
   Voice-Apps child rules b/c vs Voice-Transcription strategy 4 and correction log. Planned on
   both sides; no code. Security/privacy class; awaits a decision.
5. **medium, contradiction.** [`auto_submit` and go-ahead-now phrases let an ambient desk wake commit
   without waiting for OK](../../issues/2026-12-10-auto-submit-and-go-ahead-now-phrases-let-an-ambient-desk-wake-commit-without-waiting-for-ok.org).
   Security class (unauthenticated voice could commit input to a session); reported to audit-mgr.
   Planned; no code implements the read-back or `auto_submit`. Awaits a decision.
6. **medium, contradiction.** [The launcher hands an always-on wake to a CLI path that creates a
   task with no read-back](../../issues/2026-12-10-the-launcher-hands-an-always-on-wake-to-a-cli-path-that-creates-a-task-with-no-read-back.org).
   Slint-Tier1-Launcher-PRD handoff vs Voice-Activation / Read-Back / Dictation-Intents;
   `crates/ah-background/src/audio.rs`. Built, off by default. Security class (ambient speech
   starts agent work with no OK).

## Deferred (upheld by an independent reader, not filed; ranked)

Each was upheld by an independent reader; line numbers are at `85225edc199b`.

1. **V10, medium, design.** Say-it-check mishearings ("however", "I will") become global
   dictionary variants of the name (Voice-Activation.md:612-617), which Stage 2 applies to every
   word of every transcript (Voice-Transcription.md:19-20, 106-112). Stage 3 confirms the name on the
   corrected text (Voice-Activation.md:623-624). Proposed: apply variants only to the opening span of
   spotter-accepted utterances, and confirm on the raw transcript.
2. **V3, medium, contradiction.** "Trusted device" (Voice-Apps.md:308-310) is defined by
   Executor-Enrollment's host identity. That excludes the phone/PWA and browser targets that
   Notification Routing picks for cards (Voice-Apps.md:332-334; Notification-Routing.md:677-679,
   757-758), and it clashes with the vault meaning (Platform-Login-and-Credential-Sync.md:449-450).
3. **V4, medium, contradiction.** No defined end for an always-on utterance. `[voice.desktop]` has
   no silence key. Read-Back says no silence ends a dictation (Voice-Read-Back.md:81-85, 282), while
   Voice-Channel.md:1218, 1229, 1243 says dictation uses a 2000 ms `silence_timeout_ms`. The code uses
   1500 ms (`crates/ah-background/src/audio.rs:41`).
4. **V5, medium, design.** Desk presence uses Notification Routing's "at the screen", which needs a
   visible Agent Harbor client with recent input, and ah-background is never a screen
   (Notification-Routing.md:695-706). A user typing in another app with the launcher hidden counts
   as away, so every wake becomes a card on another device (Voice-Activation.md:78-88;
   Voice-Apps.md:346-351). The "60 s option" part was defeated (`present_screens` takes the limit
   from its caller).
5. **V9, medium, gap.** With onboarding's "every workspace" default (User-Onboarding.md:2176), the
   user-scope Manager name heard on an endpoint has no defined target workspace. Endpoints carry
   no workspace (Voice-Apps.md:552-601), and the duplicate rule "never guesses"
   (Voice-Activation.md:601).
6. **P6, medium, gap.** Gaze records use wall-clock `start_ms` (Eye-Tracking.md:189), but the
   transcription request carries no audio start instant (REST-Service/API.md:7482), and
   `TranscriptionResult` has no word timestamps (Voice-Transcription.md:258-270). So word/gaze
   alignment for anchoring cannot be built from the spec.
7. **V7, low, contradiction.** The пансион pilot manifest gives a `json` option's `schema` as a file
   path and interpolates the `json` option (Voice-Apps.md:698-714). Extensions refuses both at
   install time (Extensions.md:1172-1186; `crates/ah-extensions/src/schema.rs:2585-2589`).
8. **V8, low, gap.** The pending VA-S6 voice trigger source must exempt voice events from
   Trigger-Bindings' persist-before-ack, retention and replay (Trigger-Bindings.md:62-64, 151-163).
   Otherwise a `not` verdict's excerpt and a child's first utterance are stored
   (Voice-Apps.md:186-187, 646-650).
9. **P4, low, contradiction.** The hub's `Permissions-Policy: camera=()` (Phone-PWA.md:195;
   `crates/ah-rest-server/src/webui_assets.rs:332`) blocks the WebUI/PWA camera owner. The UI
   broker's camera-owner rule (UI-Introspection-and-Steering-Broker.md:297-300, approved later)
   relies on that owner, as do Eye-Tracking's webcam source and A.13's camera presence.
10. **P5, low, gap.** Gaze `ref` grammar (hunk id, report paragraph, `ui:<id>`, `gazeContext.page`)
    is defined nowhere (Eye-Tracking.md:81-82, 191, 220-233), and one unresolvable ref refuses the
    whole transcription. The independent reader rejected the "contradicts degrade gracefully" part: that
    line is a proposed hardware-adaptation goal.
11. **P7, low, gap.** Gaze during calls: no route carries gaze in a call, and nothing gives the
    front-end the turn span that the privacy rule needs (Eye-Tracking.md:35-36, 267-269, 309-311;
    API.md:7516-7517). FES-M16 plans acceptance, but there is no contract.
12. **P9, low, gap.** The anchor score (sum of overlap × quality, Eye-Tracking.md:262-266) is
    compared with a [0,1] `min_anchor_quality` (356). What is compared is undefined, and the
    proof of concept uses two different readings.
13. **P8, low, design.** Phone-PWA adds `[webui] public_origin` (Phone-PWA.md:59). Session-Sharing
    extended `service-base-url` to avoid a parallel key (Session-Sharing.md:744-751), and
    `platform.canonical_origin` and `public_base_url` also exist. The hosted-origin part was
    defeated (proposed, and consistent with most specs).
14. **P10, low, contradiction.** WebUI-PRD.md:3753 (`[status:proposed]`) and API.md:7513 promise
    Decline, Later and Text me from the call notification. Chrome allows two actions, and iOS
    shows none. Phone-PWA.md:44, 153 is consistent with the platforms.

Weaker candidates the finders listed but did not send for checking (not confirmed):

- Phone-PWA:47 says Android supports the Badging API; Chrome's documentation says it does not.
- Phone-PWA:52 cites WebKit bug 198277, which is fixed.
- Phone-PWA:158 links "Voice-Channel.md § Whereabouts", which is in Notification-Routing.
- The WebUI keeps two device ids (`ah.push.device-id`, `ah.attention.device_id`) against one per
  install (Notification-Routing.md:677).
- Without enrollment, an absent-case wake can only be V0, yet it is called a V1 proposal
  (Voice-Activation.md:86-88).
- The macOS path of `voice-endpoints.toml` (Voice-Apps.md:555) differs from Configuration.md:23.
- A 30 s ring buffer cannot hold `context_before` (30 s) plus up to 8 s after the hit
  (Voice-Apps.md:172, 183-184).
- Eye-Tracking front matter (Draft), its Goals (`[status:proposed]`) and its banner (approved)
  disagree.
- issues/2026-11-26-no-spec-covers-a-phone-voice-surface-for-the-inbox-voice-mode.org may now be
  stale, because specs/Phone-PWA.md exists. Not checked.

## What could not be checked

- No runtime behaviour: in light mode nothing was built, run or tested.
- Real-device platform behaviour: the iOS silent-push revocation threshold today (the WebKit source
  says more than 3), Chrome's silent-push budget, Apple's push-service status for revoked
  subscriptions, WebAPK minting on private addresses, and visionOS/iOS gaze APIs.
- Whether the call engine runs Stage 2 correction (finding 4's call case relies on
  Voice-Channel's text).
- Whether the Electron app also receives `camera=()` (P4).
- The hosted front door (platform submodule) was not read.
- Manager-Agent.md, Inbound-Agent-Policies.md and Execution-Profiles.md were only grepped.
