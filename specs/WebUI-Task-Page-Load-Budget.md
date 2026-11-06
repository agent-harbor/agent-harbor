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
- _Design:_ one cache owned by the app's session services, keyed by session id
  and query. Entries hold the body, its ETag and the time it was read. The cache
  is bounded (least recently used) and is cleared on sign-out. A cache miss is
  the same request as today.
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

## Ownership

- The hub's ETag handlers belong to the REST server; the client cache and the
  progressive ordering belong to the WebUI task-details page.
- The sidebar state rule (view switches leave the sidebars alone) is
  TDP-AREQ16 and is not part of this budget.
