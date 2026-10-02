/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Who spawned a session — resolved ONCE, in one place, for every `ah-lib`
 * fan-out.
 *
 * ## The defect this exists to close
 *
 * `SpawnSessionRequest.parentSessionIds` has existed in the Task-Orchestration
 * SDK (`js-libs/sdk/src/index.ts`) since the SDK did, and the REST handler has
 * read it and written it to the session row for just as long
 * (`crates/ah-rest-server/src/handlers/sdk.rs`). No `ah-lib` caller ever set
 * it. Every fan-out performed by `runSession` / `runSessionsConcurrently` —
 * which is how `research`, `spec`, `plan`, `implement`, `design` and
 * `milestone-execution` all spawn their sub-agents — therefore created sessions
 * with **no recorded parent**, and a supervising agent asking what a run fanned
 * out into was answered "nothing" for a fan-out of six.
 *
 * The fix is not "remember to pass the field at each of the twelve call sites".
 * That is the same opt-in that produced the gap, and it fails the next time
 * someone adds a thirteenth. Parentage is a property of **spawning**, so it
 * belongs to the spawn helper, and these are the only lines in `ah-lib` that
 * decide it.
 *
 * ## Why a union type rather than `string | undefined`
 *
 * "A spawn from outside any session is parentless" and "the environment
 * variable naming the enclosing session happens to be unset" are two different
 * statements, and conflating them is how an unset variable comes to mean
 * "root". {@link SpawnOrigin} makes the first one a *value*: `detached` is a
 * decision this module took and can be asserted on, not the absence of one.
 *
 * ## Depth is not capped at one
 *
 * The spawner is whoever is running, not whoever started the campaign. A loop
 * running *inside* a sub-session (an `ah exec` invoked by that session's agent,
 * which is how the refinement campaign's supervising agent drives its own
 * rounds) resolves THAT session as the spawner, so its sub-sessions are
 * grandchildren of the root rather than more children of it. This campaign
 * observed two agents sharing workspace clone `branch-a68cc00b` while the
 * ledger held three sessions, because the grandchild registered nowhere.
 */

import type { SpawnSessionRequest } from '@agent-harbor/sdk';

/**
 * The variable that names the session a process is running as.
 *
 * Injected by the recorder into every agent session's process environment
 * (`crates/ah-tui/src/record.rs`), and inherited by anything that session's
 * agent launches — including `ah exec`, which passes its own environment
 * through to the loop script (`crates/ah-cli/src/exec_cmd.rs`).
 *
 * Deliberately the SAME variable the notification channel already resolves a
 * recipient from (`crates/ah-cli/src/session_progress.rs`): "which session am I
 * running as" must have one answer per process, not one per subsystem.
 */
export const ENCLOSING_SESSION_ENV = 'AH_SESSION_ID';

/**
 * Who is spawning.
 *
 * `detached` is as much a result as `session` is — see the module docs on why
 * this is a union and not an optional string.
 */
export type SpawnOrigin =
  | { readonly kind: 'session'; readonly sessionId: string }
  | { readonly kind: 'detached' };

/**
 * Decide the origin from an environment, without consulting or populating the
 * per-process cache.
 *
 * Pure, so the decision is testable on its own and so a test can model a CHILD
 * process's environment without forking one.
 *
 * A blank value is `detached` **by decision**: the REST server refuses an empty
 * parent id outright (`require_tenant_parent_sessions`), so a whitespace-only
 * variable left over from an exported-but-unset shell variable would otherwise
 * turn every spawn in the run into a `400` rather than a parentless session.
 */
export function readSpawnOrigin(
  env: Record<string, string | undefined> = process.env,
): SpawnOrigin {
  const raw = env[ENCLOSING_SESSION_ENV];
  const sessionId = typeof raw === 'string' ? raw.trim() : '';
  if (sessionId === '') return { kind: 'detached' };
  return { kind: 'session', sessionId };
}

/**
 * The one resolution, cached because the session a process runs as cannot
 * change while it runs.
 *
 * `undefined` means "not yet resolved", which is why the cache holds the union
 * rather than a nullable id: `detached` is a cached ANSWER.
 */
let resolved: SpawnOrigin | undefined;

/** The session this process is running as, resolved once. */
export function spawnOrigin(): SpawnOrigin {
  resolved ??= readSpawnOrigin();
  return resolved;
}

/**
 * Forget the cached resolution.
 *
 * Exists for tests, and for one specific thing tests have to express: a
 * grandchild is spawned by a DIFFERENT process from its parent, so proving that
 * depth is not capped at one means modelling a second process's environment.
 * Forking a real one would buy nothing — the mechanism under test is entirely
 * the resolution above — and would cost the suite a process per assertion.
 *
 * The same seam, and the same reasoning, as
 * `ReviewRunSessions::with_database_path` on the Rust side.
 */
export function resetSpawnOriginForTests(): void {
  resolved = undefined;
}

/**
 * The parent ids a spawn from `origin` records, given whatever the caller
 * declared.
 *
 * The spawner's edge is always present and always the helper's: a caller cannot
 * suppress it, and it is never *replaced* by what a caller passed. What a caller
 * may add is a MERGE parent — `Task-Orchestration-SDK.md` §"Loop driver
 * patterns" spawns a supervisor naming every reviewer it must read — so the two
 * are unioned rather than one winning.
 *
 * Returns an empty array when there is nothing true to record, and
 * {@link withRecordedParentage} then omits the field entirely rather than
 * sending `[]`.
 */
export function parentSessionIdsFor(
  origin: SpawnOrigin,
  declared: readonly string[] = [],
): string[] {
  const ids: string[] = [];
  if (origin.kind === 'session') ids.push(origin.sessionId);
  for (const id of declared) {
    const trimmed = id.trim();
    if (trimmed !== '' && !ids.includes(trimmed)) ids.push(trimmed);
  }
  return ids;
}

/**
 * The request a spawn actually sends: the caller's, with parentage recorded.
 *
 * Returns a COPY. A caller that builds one request and spawns it twice (the
 * retry in `refinement.ts` does) must not find its own object mutated, and a
 * caller that reuses a request literal across widths must not accumulate
 * parents.
 *
 * A detached spawn omits `parentSessionIds` altogether rather than sending an
 * empty array, so what reaches the ledger says "no parent" in the one way the
 * REST contract spells it.
 */
export function withRecordedParentage<T extends SpawnSessionRequest>(
  request: T,
  origin: SpawnOrigin = spawnOrigin(),
): T {
  const parents = parentSessionIdsFor(origin, request.parentSessionIds ?? []);
  const { parentSessionIds: _declared, ...rest } = request;
  return (parents.length > 0 ? { ...rest, parentSessionIds: parents } : rest) as T;
}
