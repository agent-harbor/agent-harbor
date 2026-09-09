/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The durable-session read every `@agent-harbor/sdk` double owes the loops.
 *
 * `ah-lib/loops/utils.ts` treats the SSE stream as a live notification channel
 * and the session RESOURCE as the durable lifecycle record, so `waitForSession`
 * calls `sdk.readSession` on all three of its exits: after a terminal status
 * frame (`durableTerminalStatus`), after a transport failure
 * (`reconcileCollectionFailure`), and after the stream simply ends. A double
 * that omits the method therefore does not make its test independent of session
 * status -- it makes the test crash with `sdk.readSession is not a function` the
 * moment its loop spawns anything.
 *
 * Returning a COMPLETED status (rather than `undefined`, `{}`, or an active
 * status) is the load-bearing detail. `durableTerminalStatus` polls until the
 * row reaches a terminal status or `DURABLE_STATUS_TIMEOUT_MS` expires, so a
 * non-terminal answer would convert a loud missing-mock failure into a suite
 * that hangs for 30s per session. `completed` is a member of `COMPLETED_STATUSES`
 * in `ah-lib/loops/utils.ts` and short-circuits immediately, which reproduces
 * exactly the behaviour these tests had before the durable read existed: the
 * completion frame is taken at face value.
 *
 * This lives in one place so the next method added to the loops' slice of the
 * SDK has one double to update rather than a dozen.
 */

/** A durable session status the loops accept as successful completion. */
export const COMPLETED_SESSION_STATUS = 'completed';

/**
 * Report the spawned session as durably completed.
 *
 * Deliberately unconditional: none of the loop-behaviour suites that use it
 * assert anything about session status, and the ones that DO exercise the
 * status contract (`tests/session-completion.test.ts`) script their own
 * `readSession` so they can vary it.
 */
export async function readCompletedSession(): Promise<{ status: string }> {
  return { status: COMPLETED_SESSION_STATUS };
}
