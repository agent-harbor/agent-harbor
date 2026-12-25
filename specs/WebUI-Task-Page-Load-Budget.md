# WebUI Task Page: Load Budget and Progressive Rendering

> **Status:** Operator decisions of 2026-11-06, ☐ not yet implemented.
> Milestone ledger: [`2026-11-06-WebUI-Task-Page-Perf.milestones.org`](../milestones/2026-11-06-WebUI-Task-Page-Perf.milestones.org).
> Related: [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md) (TDP-AREQ1 instant Next, TDP-AREQ16 sidebars across view switch).

The operator opened a session on the hub from a MacBook on the same LAN and
reported slow loading:

> "The app took quite some time to load the session data. It should be hitting
> some caches ... [the operator's laptop] is just a few milliseconds away ... perhaps the
> page is trying to load too much before anything gets displayed."

and, after an error:

> "'Try again' after an error also reloaded slowly."

The requirements below are numbered `PLB-AREQ1` to `PLB-AREQ6`. Each has a
design and an observable check. The quoted words are the operator's.

## Measured baseline

Not yet measured. The hub (pin11) is reachable: its root URL returns 200 in
about 7 ms from the development workstation. The session data routes need an
authenticated session, and the sign-in for this measurement is a one-time link
the operator has not yet provided. The baseline waterfall (every request, its start, its
duration and its size, first paint and first meaningful content) is the first
deliverable of milestone `PLB-M1` and is recorded here when taken.

Known from the code, before measurement:

- The session and history reads are not conditional. The REST server emits no
  `ETag` or `Last-Modified` for session details or history pages (the only
  `etag` handling is in the workflow SDK handlers), so a revisit always
  downloads the full body.
- The page keeps no client cache of session details across page loads. A warm
  page (TDP-AREQ1) is kept mounted only while the app is open; a full reload or
  a retry after an error fetches everything again.
- The history sidebar query runs on the same page load as the session detail
  and the activity events. Its step-up check (SDS6, `stepUpRequirement`) runs
  before any history is served, so it sits on the critical path of the sidebar
  but not of the header.

## PLB-AREQ1: First meaningful content within 300 ms on the LAN

The page shows its header and either the terminal snapshot or the activity
timeline within 300 ms of navigation start, measured from a client on the LAN
to the hub.

- _Rationale:_ the operator: "[the operator's laptop] is just a few milliseconds away."
  A LAN round trip is a few milliseconds, so the budget is spent on server time
  and on the number of round trips, not on distance.
- _Design:_ "first meaningful content" is the first frame in which the header
  (breadcrumb and title) and the central column (terminal snapshot or the first
  activity rows) are painted. Its timing is taken from `performance.now()` at
  navigation start, with the Playwright trace as evidence.
- _Observed:_ a Playwright perf test (`PLB-M3`) loads a session on a hub that
  serves the recorded fixture on the LAN, and fails if that frame is later than
  300 ms (p75 of five loads). The same test runs against the real hub in the
  measurement job; the threshold does not change between the two.

## PLB-AREQ2: Shell first, then the terminal, then the sidebars; nothing waits on the slowest request

The page renders in this order, and each stage paints as soon as its own data
is in, without waiting for any later stage:

1. the shell (header, breadcrumb, the sidebar frames) from the app bundle, with
   no request;
2. the terminal snapshot or the activity timeline;
3. the activity strip and the sidebars (changes, task list), each filling when
   its own request completes.

- _Rationale:_ the operator: "perhaps the page is trying to load too much before
  anything gets displayed."
- _Design:_ no stage reads the result of a later stage. The sidebar queries
  are issued after the first content has been requested, not before, and a
  slow or failed sidebar request shows that sidebar's own loading or stale
  state (TDP-AREQ12), never blocking the centre column.
- _Observed:_ a Playwright test records the order of the first paint of each
  stage and fails if the centre column waits for a request issued by the
  sidebar, or if the shell waits for any request.

## PLB-AREQ3: Conditional requests against the hub

Session details and history pages carry a strong `ETag`. A client that has a
copy sends `If-None-Match`, and a revisit whose data has not changed gets
`304 Not Modified` with no body.

- _Rationale:_ the operator: "It should be hitting some caches."
- _Design:_ the ETag is a digest of the response's content, so a change in
  any field of the body changes it. The hub's session and history handlers
  compute it; the client keeps the ETag next to the cached body (PLB-AREQ4)
  and sends it back on the next read. A `304` answers with the cached body,
  which is the same bytes the server would have sent.
- _Observed:_ a server test requests a session detail twice with
  `If-None-Match`, expects `304` with an empty body on the second request, and
  a changed session returns `200` with a new ETag. The Playwright perf test
  counts the `304` responses on a revisit.

## PLB-AREQ4: An in-memory client cache makes revisits and Next instant

Session details, activity events and history pages are kept in memory per
session for the life of the app. A revisit or a Next press paints from the
cache at once and revalidates in the background (stale while revalidate); the
network result replaces the cached copy only when it differs.

- _Rationale:_ the operator asked for "an in-memory client cache so revisits and
  Next are instant." TDP-AREQ1 already keeps warm pages mounted; this covers
  the pages that were not warm.
- _Design:_ one cache owned by the app's session services, keyed by viewer,
  session id and query, so one viewer's entries never paint for another.
  Entries hold the body, its ETag and the time it was read. The cache is
  bounded (least recently used) and is cleared on sign-out; a `403` or an
  unanswered step-up challenge removes the refused workspace's entries
  (TDP-AREQ12 in
  [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md#tdp-areq12-the-sessions-sidebar-never-silently-empties)).
  A cache miss is the same request as today.
- _Observed:_ a Playwright test visits session A, then B, then A again and
  asserts that the second visit to A paints its header within one frame and
  issues exactly one conditional request for A.

## PLB-AREQ5: "Try again" after an error is no slower than a first load

A failed read leaves the last good data on screen with a stale notice (TDP-AREQ12).
"Try again" reissues only the failed reads, reuses the cache for the rest, and
completes within the same budget as PLB-AREQ1.

- _Rationale:_ the operator: "'Try again' after an error also reloaded slowly."
- _Design:_ the retry does not reload the page, does not clear the cache and
  does not reissue reads that succeeded. Only the failed reads run again, with
  their ETag.
- _Observed:_ a Playwright test makes the session read fail once, clicks "Try
  again" and asserts that only that read is repeated and that the header
  returns within the PLB-AREQ1 budget.

## PLB-AREQ6: The history step-up must not add latency to the sidebar it guards

The history read budget and its step-up (SDS6) are measured, and the page
reports how much latency the step-up adds. If the step-up is on the critical
path of the first content, it moves to the sidebar, as PLB-AREQ2 requires.

- _Rationale:_ the operator asked whether "the history read budget's step-up
  adds latency." The answer is a measured number, not an assumption.
- _Design:_ the step-up check runs when the history sidebar is first read. It
  is not awaited by the centre column, and a step-up prompt appears in the
  sidebar only. The added latency is the time from the history request to the
  step-up decision, reported as its own waterfall entry.
- _Observed:_ the measurement job records the step-up's share of the sidebar
  load on the hub. The perf test fails if the step-up delays the first content
  of the page.

## PLB-AREQ7: Origin-relayed panels never hold the page, and fail fast

The changed files, the snapshot list, the diff, the participants and the
per-file diff of a session are answered by the machine running it, relayed by
the hub. Such a panel does not hold the header, the terminal or the activity,
and when its machine does not answer it says so at once.

The operator, 2026-11-06, reproducing on the hub: "GET
`/api/v1/sessions/{id}/files?page=1&perPage=100` and `.../fs-snapshots` each hang
30 s on the hub … then return 503 `{code: origin_no_answer, 'the machine running
this session did not answer'}`. The page waits on them."

- _Relay timeout:_ the hub waits **5 s** for a panel read. This is safe because a daemon answers a relayed panel read during a live capture at once with `503 inspection_in_progress` (`session_git::relayed`), never holding it for the 10 s answer deadline; the capture-in-progress answer therefore arrives well inside 5 s during a live capture (not for a finished session, whose diff is computed in full and can exceed 5 s; see the trade-off below). Daemons older than this change still hold a relayed read for the full 10 s deadline, so the hub would answer `origin_no_answer` while they capture: the fix needs the daemon upgrade. The reads are: `request_diff`,
  `request_participants`, `request_fs_snapshots`, `request_files`,
  `request_file_metadata` and `request_file_diff` (constant
  `DAEMON_PANEL_ANSWER_TIMEOUT`, `crates/ah-rest-server/src/daemon_channel.rs`).
  Logs and file content keep the 30 s `DAEMON_ANSWER_TIMEOUT`, because their
  bodies can be large. A silent machine gets `503 origin_no_answer` after 5 s,
  not 30 s. The relay is the daemon channel, introduced by commit `b774f8b1c`
  (Self-Hosted-Fleet M20); its author is the hub maintainer, so the change is
  made there and this spec is the place the value is stated.
- _Trade-off (open, for the operator):_ the 5 s hub timeout also bounds a finished session's diff, which is computed in full on each read and can exceed 5 s for a large change. Such a read answers `origin_no_answer` and the retry is likely to fail the same way. The fix is a cached result for a finished session (not yet built); until then a large finished diff may need the operator to choose a longer timeout for that one read.
- _Fleet sessions:_ the changed files of a session that runs on another machine of the
  fleet (task label `agentHarbor.server`) are not relayed by the daemon the WebUI talks
  to, and `GET /sessions/{id}/files` answers 404. The Modified Files panel then says
  "The files of a session on another machine are not available through this daemon." as
  a muted notice, not the yellow "Session with ID ... not found"; a 404 on a local
  session keeps the server's message. Observed: `session-inspection-errors.test.ts`.
- _Page:_ each panel is a relayed panel (`lib/relayed-panel.ts`), a plain signal
  and not a `createResource`. A resource registers with the route's Suspense
  boundary, which holds the whole page while any registered resource is pending;
  a relayed panel never does. While its read is in flight the panel shows
  loading; on a `503` it shows "The machine running this session is not
  answering. Retry." The panel can read again (`refetch`); a visible retry control is
  outstanding. The header, the terminal and the
  activity render regardless.
- _Observed:_ a Rust test (`plb_areq7_silent_origin_fails_a_panel_read_in_five_seconds`)
  holds the channel silent and checks the read fails between 5 s and 8 s; a
  second checks logs keep 30 s. A route test
  (`plb_areq7_a_machine_that_never_answers_does_not_hold_the_page`) holds the
  files and snapshot reads open forever and checks the terminal and the header
  still render. Unit tests in `lib/__tests__/relayed-panel.test.ts` cover the
  pending, failed, stale and cleared states.

## PLB-AREQ8: The sidebar state lives above the page

The operator, 2026-11-06: "The sidebar state is forgotten on the page's periodic
self-refresh and when switching tasks." The sidebar state is the files sidebar's
visibility, per session, and it must survive a remount of the page, a switch to
another task and back, and a reload of the tab.

- _Design:_ `lib/sidebar-state.ts` is a store keyed by session id. It is owned
  by the viewer state the route creates (`createTaskDetailsViewerState`), not by
  the page, so a rebuilt page reads what the store holds. Each write is saved to
  `sessionStorage` under `ah.taskDetails.sidebarState`, bounded to the 50 most
  recently changed sessions, and read back defensively: a malformed or blocked
  storage starts empty and never fails the page.
- _Scope:_ the task list's open or closed state stays app-wide, as TDP-AREQ1
  requires for the pages kept mounted; it is not per session.
- _Not yet:_ the read-only file open in the files sidebar is not restored after
  a remount. It is outstanding in the milestone ledger.
- _Observed:_ unit tests in `lib/__tests__/sidebar-state.test.ts` check per-session
  isolation, that a rebuilt store keeps what was saved, the malformed and blocked
  storage cases, and the bound. A page-level test remounts the page on the same
  session storage and checks the files sidebar is still closed.

## Ownership

- The hub's ETag handlers belong to the REST server; the client cache and the
  progressive ordering belong to the WebUI task-details page.
- The sidebar state rule (view switches leave the sidebars alone) is
  TDP-AREQ16 and is not part of this budget.

## PLB-AREQ9: No infinite animation runs on an idle page

The operator, 2026-11-06, measuring the hub with Chrome 156 and an idle tab: the
dashboard ran 18 infinite pulse animations and used about 8 % renderer CPU
while idle. The same kind of animation delayed the terminal echo (R26).

- _Design:_ `app.css` caps `.animate-pulse`, `.animate-ping` and `.animate-bounce`
  to three cycles, so each ends on its last frame. Reduced motion already runs
  each for one cycle. The status a pulse shows stays visible after it stops.
- _Observed:_ `webui/app/src/__tests__/idle-motion.test.ts` reads the real
  stylesheet: the cap exists, no rule makes these markers infinite, and reduced
  motion still caps them. The measured idle CPU is the Playwright job's
  (milestone M3), not this unit test.

## PLB-AREQ10: An idle page sends few requests

The operator, 2026-11-06, on the hub: an idle task page made about 120 API
requests in 30 s. The approval, domain-approval, suggestion and login-request
lists were each polled every 2 s whether or not anything was waiting.

- _Design:_ one helper, `lib/backed-off-poll.ts`, runs all four polls. It polls
  at 2 s while the list has something pending, doubles toward a 15 s ceiling
  while quiet (5 s for the two approval lists, which a blocked agent waits on), uses 30 s while the document is hidden, and polls at once when the
  tab becomes visible. A failing poll counts as quiet, so it backs off.
- _Trade-off:_ a new pending item can wait up to 15 s to appear while the list
  is quiet. That is the price of the request count; a live event stream would
  remove it and is the next step.
- _Observed:_ `lib/__tests__/backed-off-poll.test.ts` runs the real poll on fake
  timers: an idle source is polled at most six times in 30 s, a busy one sixteen
  times, a hidden document once in 30 s, and visibility restores the cadence.
- _A missing endpoint is asked once:_ for a hub session (task label
  `agentHarbor.server`) the daemon does not relay the sudo-approval, domain-approval and
  suggestion lists, and each answers 404 (live check on macOS, 2026-11-06: about three
  requests a second for nothing, for the focused session and the warmed next item). A
  poll that gets a 404 reports `gone`, and the helper parks it: nothing is sent until the
  focused session changes or the tab becomes visible again. Observed:
  `hooks/__tests__/useApprovalPollsMissingEndpoint.test.tsx` runs the three real hooks over a 404
  for 60 s and expects one request per session.
- _Not yet:_ the `/sessions/{id}/events` poll the operator saw about once a
  second has not been located in the task page code; it is outstanding.
