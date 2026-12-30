/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { sdk, type SpawnSessionRequest, type TaskSessionInfo } from '@agent-harbor/sdk';
import {
  flagBool,
  flagList,
  flagNumber,
  flagOptional,
  flagString,
  ledgerDirForDomain,
  parseArgs as parseArgvTail,
  parseRefinementDomain,
  quoteArg,
  renderTemplate,
  unresolvedPlaceholders,
  type ParsedArgs,
  type RefinementDomain,
} from '@agent-harbor/workflow-sdk';
import * as fs from 'fs';
import * as path from 'path';
import { spawnOrigin, withRecordedParentage } from './spawn-parentage.js';

export type { ParsedArgs, RefinementDomain };
export { flagBool, flagList, flagNumber, flagOptional, flagString };

/** Terminal session statuses reported over the event stream. */
const COMPLETED_STATUSES = new Set([
  'completed',
  'succeeded',
  'done',
  // The resource-axis terminal states (M3 of
  // `milestones/2026-10-01-agentic-ux-improvements.milestones.org`): the work
  // ended, with its resources still held (`finished`) or released
  // (`reclaimed`). Neither is a verdict, and neither belongs in
  // `FAILED_STATUSES` — grouping them with the failures would turn "this
  // session has ended" into "this session failed".
  //
  // Be aware of what this set does in the two places that are NOT
  // `durableTerminalStatus`: at the reconciliation points below it is the
  // SUCCESS predicate, so a session whose row reads `finished` or
  // `reclaimed` is reconciled as having completed rather than raising
  // `SessionFailedError`. That is the right side to be wrong on — the
  // alternative is to poll for the full `DURABLE_STATUS_TIMEOUT_MS` and then
  // fail a session that in fact ended — and it is currently unreachable for
  // `ah-lib`'s own sessions, which no writer puts into either state. If a
  // loop session ever can reach them, the verdict reconciliation wants its
  // own set rather than this one.
  'finished',
  'reclaimed',
]);
const FAILED_STATUSES = new Set([
  'failed',
  'error',
  'cancelled',
  'canceled',
  'stopped',
  'timed_out',
]);
const ACTIVE_STATUSES = new Set([
  'queued',
  'provisioning',
  'running',
  'pausing',
  'paused',
  'resuming',
  'stopping',
]);

export class SessionFailedError extends Error {
  constructor(
    readonly sessionId: string,
    reason: string,
  ) {
    super(`Session ${sessionId} failed: ${reason}`);
    this.name = 'SessionFailedError';
  }
}

/**
 * How long a terminal status frame may run ahead of the durable session row.
 *
 * The gap is the reap in `crates/ah-rest-server/src/executor.rs` noticing the
 * process handle finished, so it is normally milliseconds; the budget only has
 * to outlast a loaded machine. Polling (rather than waiting for a second frame)
 * keeps this bounded even when the reap's own frame is missed or coalesced.
 *
 * This is NOT an operator deadline: it never cancels a session and never fails
 * one. If it expires, the caller simply goes back to reading the stream.
 */
const DURABLE_STATUS_TIMEOUT_MS = 30_000;
const DURABLE_STATUS_POLL_MS = 50;

/**
 * Wait for the durable session row to catch up with a terminal status frame.
 *
 * Returns true once the row reaches ANY terminal status, which is the point the
 * reap has run and the workspace writes are observable. Returns false if the row
 * has not caught up in time, leaving the caller to keep consuming the stream
 * rather than treating a stale row as an answer.
 *
 * Deliberately does NOT fail the session when the row says `failed` while the
 * stream said completed. This exists to fix a TIMING defect; that contradiction
 * is a separate, pre-existing one -- the amp backend finishes its work and
 * leaves a `failed` row, so `loop_mode_design_rigid_amp` passes today on the
 * completed frame alone. Adjudicating the disagreement here would turn a
 * bookkeeping bug into a loop failure and regress that test, so the frame stays
 * authoritative for the VERDICT and the row is consulted only for TIMING. The
 * disagreement is logged rather than swallowed, so it stays visible until the
 * amp status path is fixed at its source.
 */
async function durableTerminalStatus(sessionId: string): Promise<boolean> {
  const deadline = Date.now() + DURABLE_STATUS_TIMEOUT_MS;
  for (;;) {
    const session = await sdk.readSession(sessionId);
    const status = session.status?.toLowerCase();
    if (status && FAILED_STATUSES.has(status)) {
      console.warn(
        `     note: session ${sessionId} reported a completed status frame but its durable ` +
          `record says "${status}"; proceeding on the frame`,
      );
      return true;
    }
    if (status && COMPLETED_STATUSES.has(status)) return true;
    if (Date.now() >= deadline) return false;
    await new Promise(resolve => setTimeout(resolve, DURABLE_STATUS_POLL_MS));
  }
}

/** Failure raised when an explicit operator session deadline expires. */
export class SessionTimeoutError extends Error {
  constructor(
    readonly sessionId: string,
    readonly timeoutMs: number,
  ) {
    super(`Session ${sessionId} timed out after ${timeoutMs}ms`);
    this.name = 'SessionTimeoutError';
  }
}

/**
 * Wait for a spawned session to finish by consuming its SSE stream.
 *
 * A final turn (`turn_complete` with `final`) is only a candidate completion;
 * the durable session resource must confirm it. Terminal status events remain
 * authoritative when they arrive on the stream. A stream that ends without a
 * terminal status is reconciled against that resource rather than treated as
 * success merely because the child emitted output.
 */
export async function waitForSession(sessionId: string, timeoutMs?: number): Promise<void> {
  if (
    timeoutMs !== undefined &&
    (!Number.isSafeInteger(timeoutMs) || timeoutMs <= 0 || timeoutMs > 2_147_483_647)
  ) {
    throw new RangeError('timeoutMs must be a positive safe integer no greater than 2147483647');
  }

  let sawTurnComplete = false;
  const abort = new AbortController();
  const timeoutError =
    timeoutMs === undefined ? undefined : new SessionTimeoutError(sessionId, timeoutMs);
  let timeoutHandle: ReturnType<typeof setTimeout> | undefined;
  let timedOut = false;

  // The default path deliberately schedules nothing. Session completion,
  // cancellation, stream failure, and durable-status reconciliation remain
  // the lifecycle boundaries for long-running work.
  if (timeoutMs !== undefined) {
    timeoutHandle = setTimeout(() => {
      timedOut = true;
      abort.abort(timeoutError);
    }, timeoutMs);
  }

  const cancelAfterTimeout = async (): Promise<never> => {
    await sdk.cancelSession(sessionId).catch(() => {});
    throw timeoutError!;
  };

  const reconcileCollectionFailure = async (collectionError: unknown): Promise<void> => {
    let session: TaskSessionInfo;
    try {
      // Do not reuse the deadline-aborted signal here. The durable resource is
      // the authority for the completion-vs-timeout race, so it must get one
      // final read before an active session is cancelled.
      session = await sdk.readSession(sessionId);
    } catch {
      // Neither a REST failure nor a cancellation failure may replace the event
      // transport error or the operator's typed deadline.
      if (timedOut && timeoutError !== undefined) throw timeoutError;
      throw collectionError;
    }

    const status = session.status?.toLowerCase();
    if (status && COMPLETED_STATUSES.has(status)) return;
    if (status && FAILED_STATUSES.has(status)) {
      throw new SessionFailedError(sessionId, status);
    }
    if (
      timedOut &&
      timeoutError !== undefined &&
      status !== undefined &&
      ACTIVE_STATUSES.has(status)
    ) {
      return cancelAfterTimeout();
    }
    if (timedOut && timeoutError !== undefined) throw timeoutError;
    throw collectionError;
  };

  try {
    try {
      for await (const event of sdk.subscribeEvents(sessionId, abort.signal)) {
        const e = event as { type?: string; final?: boolean; status?: string; error?: string };

        if (e.type === 'turn_complete' && e.final) {
          // A final turn is not the durable session boundary. In particular, an
          // agent can emit it before its recorder flushes tool-driven workspace
          // edits and before REST stores the terminal session status.
          sawTurnComplete = true;
          continue;
        }
        if (e.type === 'session_completed') {
          // Older/mock servers may expose this notification, but the durable
          // session status is the completion boundary used by the loop.
          continue;
        }
        if (e.type === 'session_error') {
          throw new SessionFailedError(sessionId, e.error ?? 'session_error');
        }

        const status = e.status?.toLowerCase();
        if (status && FAILED_STATUSES.has(status)) {
          throw new SessionFailedError(sessionId, status);
        }
        if (status && COMPLETED_STATUSES.has(status)) {
          // A terminal status FRAME is not by itself the durable boundary, and
          // the claim that the store "persists a status event before
          // broadcasting it" conflated two different records. Agent-sourced
          // terminal frames exist: ACP `session_ended` / `exitCode == 0` is
          // mapped to `Completed` in `crates/ah-tui/src/acp_client.rs` and
          // forwarded verbatim by the task-manager socket path in
          // `crates/ah-rest-server/src/executor.rs`. That path reaches
          // `append_and_broadcast_event` (`crates/ah-rest-server/src/models.rs`),
          // which appends the EVENT and broadcasts it but never sets
          // `session.status`; only the reap, gated on `handle.is_finished()`,
          // writes the row.
          //
          // So the frame can arrive while the agent -- and the shell grandchild
          // still writing the workspace -- are alive. The design loops then read
          // a review verdict before the write lands and re-run the round, which
          // is the surplus scoring round behind the nondeterministic
          // `loop_modes` failures: a concept scored below the bar once too
          // often, on a per-concept cursor that was in fact perfectly
          // independent.
          //
          // Wait for the row, which only the reap sets.
          if (await durableTerminalStatus(sessionId)) return;
          continue;
        }
      }
    } catch (error) {
      // A terminal status frame is itself emitted after persistence. Everything
      // else (deadline abort, closed socket, fetch/iterator error) is a live
      // channel failure and must be reconciled with the durable resource.
      if (error instanceof SessionFailedError) throw error;
      await reconcileCollectionFailure(error);
      return;
    }

    // SSE is a live notification channel, while the session resource is the
    // durable lifecycle record. A stream may close after the process completed
    // but before its final status frame reaches this subscriber; consult the
    // record so concurrent loop phases do not race the workspace flush. The
    // same signal keeps an explicit deadline effective during reconciliation.
    let session: TaskSessionInfo;
    try {
      session = await sdk.readSession(sessionId, abort.signal);
    } catch (error) {
      if (timedOut && timeoutError !== undefined) {
        await reconcileCollectionFailure(timeoutError);
        return;
      }
      throw error;
    }
    const status = session.status?.toLowerCase();
    if (status && COMPLETED_STATUSES.has(status)) return;
    if (status && FAILED_STATUSES.has(status)) {
      throw new SessionFailedError(sessionId, status);
    }
    throw new SessionFailedError(
      sessionId,
      sawTurnComplete
        ? `session status is ${session.status ?? 'unknown'} after its final turn`
        : 'event stream ended before the session completed',
    );
  } finally {
    if (timeoutHandle !== undefined) clearTimeout(timeoutHandle);
  }
}

/**
 * Spawn a session, log its id, and wait for it to finish.
 *
 * PARENTAGE IS RECORDED HERE, and only here. Every `ah-lib` fan-out funnels
 * through this function — `runSessionsConcurrently` included, which is why it
 * delegates rather than calling `sdk.spawnSession` itself — so a spawn is
 * parented without its call site opting in, and a thirteenth call site added
 * next month is parented too. See `./spawn-parentage.ts` for why the enclosing
 * session is resolved in one place and why a spawn outside any session is
 * parentless by construction rather than by an unset variable.
 */
export async function runSession(
  label: string,
  request: SpawnSessionRequest,
  timeoutMs?: number,
): Promise<TaskSessionInfo> {
  const session = await spawnSession(label, request);
  await waitForSession(session.id, timeoutMs);
  return session;
}

/**
 * Spawn a session and return as soon as the daemon has accepted it, without
 * waiting for it to finish.
 *
 * The half of {@link runSession} a loop needs when the session's END is not
 * what it waits for — speculative research launches its branches and then
 * waits for the user's answer, not for the branches. It records parentage
 * exactly as `runSession` does, because it is the same spawn: there is one
 * path into `sdk.spawnSession` in `ah-lib`, and this is it.
 */
export async function spawnSession(
  label: string,
  request: SpawnSessionRequest,
): Promise<TaskSessionInfo> {
  console.log(`  -> ${label}`);
  const origin = spawnOrigin();
  const session = await sdk.spawnSession(withRecordedParentage(request, origin));
  console.log(
    `     session ${session.id}${
      origin.kind === 'session' ? ` (child of ${origin.sessionId})` : ''
    }`,
  );
  return session;
}

/**
 * Spawn every request, at most `limit` of them active at a time.
 *
 * `limit` is REQUIRED to be meaningful rather than defaulted to "all", because
 * how many of these may overlap is a property of the WORKING COPY they share,
 * not of the call site. `ah implement`'s reviewers are the worked example: in a
 * shared in-place checkout two of them racing on the same files and the same
 * test run is the interference `Long-Horizon-Task-Execution.md` says the
 * orchestrator must treat as a deliberate opt-in, and a fan-out helper whose
 * only mode was "all at once" is what made that opt-in unexpressible. The
 * default stays `Infinity` so the callers that genuinely have no shared
 * resource (`rigid/design.ts`'s independent target renders) read unchanged.
 *
 * Results come back in REQUEST order, not completion order, so a caller can
 * pair them with whatever it derived the requests from.
 */
export async function runSessionsConcurrently(
  requests: Array<{ label: string; request: SpawnSessionRequest }>,
  limit = Number.POSITIVE_INFINITY,
  timeoutMs?: number,
): Promise<TaskSessionInfo[]> {
  if (!(limit >= 1)) {
    throw new Error(`session concurrency must be at least 1, got ${limit}`);
  }
  if (limit >= requests.length) {
    return Promise.all(requests.map(({ label, request }) => runSession(label, request, timeoutMs)));
  }

  const results: TaskSessionInfo[] = new Array(requests.length);
  let next = 0;
  const worker = async (): Promise<void> => {
    for (;;) {
      const index = next++;
      if (index >= requests.length) return;
      const { label, request } = requests[index];
      results[index] = await runSession(label, request, timeoutMs);
    }
  };
  // A rejected worker must not leave its siblings running unobserved, so every
  // worker is awaited together and the first failure is what propagates.
  await Promise.all(Array.from({ length: Math.floor(limit) }, () => worker()));
  return results;
}

/**
 * Parse `process.argv` (or an explicit argv tail) into flags and positionals.
 *
 * Accepts both `--name value` and `--name=value`; see
 * `@agent-harbor/workflow-sdk`'s `parseArgs` for the full contract.
 */
export function parseArgs(argv: string[] = process.argv.slice(2)): ParsedArgs {
  return parseArgvTail(argv);
}

/** The free-form goal: the positional arguments joined back together. */
export function goalOf(args: ParsedArgs): string {
  return args.positional.join(' ');
}

/**
 * The agent a hand-off names, or nothing — never a guess.
 *
 * Absent rather than empty when unset, because `""` is an unknown agent NAME
 * and the SDK answers an unknown name with a 400. The two facts a caller has to
 * tell apart are "no agent was named" and "this agent was named"; a default
 * substituted here would collapse them.
 */
export function namedAgent(args: ParsedArgs): string | undefined {
  const agent = flagString(args, 'agent', '').trim();
  return agent ? agent : undefined;
}

/**
 * The agent a hand-off runs, or a refusal that says how to name one.
 *
 * This exists because of the failure it replaces, twice over. A hand-off that
 * answered "which agent?" with a hardcoded `'claude'` produced M14's eight
 * matrix cases and then M22's five: `ah spec new --deep` generated its suite as
 * the agent the operator named and then supervised the whole refinement
 * campaign as Claude, reaching every assertion about the documents while
 * running an agent nobody had asked for. The defect is not any one call site —
 * both milestones fixed the call sites of their day — it is the MECHANISM of a
 * silent default, so the mechanism is what is removed.
 *
 * A refusal is the right answer rather than a harsh one. A campaign runs for
 * minutes to hours and bills every turn of it; being told at the start that the
 * invocation never said which agent to bill costs one line, and being told
 * nothing costs the whole campaign. The message therefore names the flag rather
 * than merely reporting the absence.
 *
 * The deployment-wide default is NOT re-implemented here. It lives where an
 * operator configures it (`execution.default-agent`, applied server-side), so
 * this refusal leaves that one explicit, configured default in place and takes
 * away only the invented one.
 */
export function requireNamedAgent(args: ParsedArgs, handoff: string): string {
  const agent = namedAgent(args);
  if (agent) return agent;
  throw new Error(
    `${handoff} was given no agent to run.\n\n` +
      'Name one with `--agent <name>` (e.g. `--agent claude`, `--agent codex`).\n\n' +
      'This is refused rather than defaulted on purpose: a hand-off that picked ' +
      'an agent for you would run a whole campaign as an agent nobody named, ' +
      'which is the defect this refusal exists to prevent.',
  );
}

/**
 * The ah-lib this loop script belongs to: the nearest directory above the
 * script's own (`<ah-lib>/dist/loops`, or `<ah-lib>/loops` when run from
 * source) that holds an ah-lib's `workflows/` and `review-agents/`.
 */
function ownAhLib(): string | undefined {
  let dir = __dirname;
  for (let depth = 0; depth < 3; depth++) {
    if (
      fs.existsSync(path.join(dir, 'workflows')) &&
      fs.existsSync(path.join(dir, 'review-agents'))
    ) {
      return dir;
    }
    const parent = path.dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return undefined;
}

/**
 * An environment value that names a directory by its absolute path. A relative
 * one would be found in the working directory, so it does not count.
 */
function absoluteDir(value: string | undefined): string | undefined {
  return value && path.isAbsolute(value) ? value : undefined;
}

/**
 * The ah-lib base roots, highest first: `AH_LIB_DIR`, the ah-lib `ah` ran this
 * script with (the person's `--ah-lib`, or this ah's own), then the ah-lib this
 * script belongs to. Never an overlay, never the working directory.
 */
export function ahLibBaseRoots(): string[] {
  const roots: string[] = [];
  const given = absoluteDir(process.env.AH_LIB_DIR);
  if (given) roots.push(given);
  const own = ownAhLib();
  if (own) roots.push(own);
  return [...new Set(roots.map(root => path.resolve(root)))];
}

/**
 * Resolve a path inside the ah-lib asset tree (`agents/`, `skills/`,
 * `workflows/`, …).
 *
 * The resolution order mirrors the Rust `AhLib` loader's: overlay first, then
 * base. The overlay is the one the person named (`--ah-lib-overlay`, or their
 * trusted configuration), which `ah exec` exports as `AH_LIB_OVERLAY_DIR`. The
 * base roots are {@link ahLibBaseRoots}. Both environment values count only as
 * absolute paths. Nothing is looked up in the working directory: it is the
 * repository being worked on, and a prompt or playbook found there would be
 * the repository's choice (`specs/Configuration.md` § "`[ah-lib]` Section"),
 * so a checkout's `.ah/ah-lib-overlay`, `.ah/program-authoring` or `ah-lib/`
 * is not consulted.
 */
export function ahLibCandidates(...segments: string[]): string[] {
  const roots: string[] = [];
  const overlay = absoluteDir(process.env.AH_LIB_OVERLAY_DIR);
  if (overlay) roots.push(overlay);
  roots.push(...ahLibBaseRoots());
  if (roots.length === 0) {
    throw new Error(
      `cannot find ${segments.join('/')}: this loop script is not inside an ah-lib and ` +
        'AH_LIB_DIR is not set; it does not look in the working directory. Run it through ' +
        '`ah exec`, or set AH_LIB_DIR to the ah-lib to use.',
    );
  }
  return [...new Set(roots.map(root => path.resolve(root)))].map(root =>
    path.join(root, ...segments),
  );
}

export function ahLibPath(...segments: string[]): string {
  const candidates = ahLibCandidates(...segments);
  return candidates.find(candidate => fs.existsSync(candidate)) ?? candidates[0];
}

/** Read an ah-lib asset, with an error that names every path that was tried. */
export function readAhLibAsset(...segments: string[]): string {
  const candidates = ahLibCandidates(...segments);
  const found = candidates.find(candidate => fs.existsSync(candidate));
  if (!found) {
    throw new Error(
      `ah-lib asset not found: ${segments.join('/')}\nlooked in:\n${candidates
        .map(candidate => `  ${candidate}`)
        .join('\n')}`,
    );
  }
  return fs.readFileSync(found, 'utf8');
}

/** Whether an ah-lib asset exists (used for per-target template overrides). */
export function ahLibAssetExists(...segments: string[]): boolean {
  return fs.existsSync(ahLibPath(...segments));
}

/**
 * Load a prompt template from `ah-lib/workflows/` and substitute its variables.
 *
 * Every prompt a loop sends to an agent lives in ah-lib rather than in the loop
 * script, so it participates in the `--ah-lib` / `--ah-lib-overlay` resolution
 * order and an operator can override any of them without rebuilding.
 *
 * A placeholder left unsubstituted is an error: a prompt that reaches an agent
 * still containing `{{OUTPUT_PATH}}` produces confidently wrong work, and the
 * failure is far cheaper to see here.
 */
export function renderWorkflowTemplate(relativePath: string, vars: Record<string, string>): string {
  const segments = relativePath.split('/');
  const rendered = renderTemplate(readAhLibAsset('workflows', ...segments), vars);

  const unresolved = unresolvedPlaceholders(rendered);
  if (unresolved.length > 0) {
    throw new Error(
      `workflows/${relativePath} left placeholders unsubstituted: ${unresolved.join(', ')}`,
    );
  }
  return rendered;
}

/**
 * Drop a leading YAML front-matter block, tolerating a UTF-8 BOM before it.
 *
 * Exported so the BOM branch is assertable: `renderReviewHarness` reads one
 * fixed asset off disk, and that asset has no BOM, so a test driving only the
 * public function can never reach this path. The BOM is written as the escape
 * `\uFEFF` rather than as the character itself: a literal U+FEFF is invisible
 * in every editor and diff, so a stray deletion would silently turn a BOM'd
 * document back into a prompt beginning with `---`.
 */
export function stripLeadingFrontMatter(doc: string): string {
  return doc.replace(/^\uFEFF?---\r?\n[\s\S]*?\r?\n---\r?\n/, '');
}

/**
 * `Shared-Review-Harness.md`, rendered for one report path: the ONE harness
 * rendering both the milestone review round ({@link renderReviewHarness}) and
 * `ah review` (`composeReviewerPrompt` in `./review-prompts.ts`) send.
 *
 * The substitution is a literal replace-all of the exact token
 * `${output_file}`, which is byte-for-byte what the Rust composer did
 * (`harness.replace("${output_file}", path)`). It deliberately does NOT go
 * through `renderTemplate`: that helper also rewrites `${ output_file }` (with
 * inner spaces) and `{{output_file}}`, and its two passes run one after the
 * other, so a path that itself contained a placeholder spelling could be
 * substituted twice. An overlay harness authored against the `ah review`
 * contract must render exactly as it always has, and a report path is opaque
 * data, never template text.
 *
 * The YAML front matter is dropped (see {@link renderReviewHarness} for why a
 * prompt must never begin with `---`); both callers' prompts now reach the agent
 * as a session prompt, so both need it gone. The result is trimmed so the join
 * that follows controls the spacing between the harness and what comes after it.
 *
 * This lives here rather than in `./review-prompts.ts` because that module
 * imports this one; putting it there would make the two import each other.
 */
export function renderSharedReviewHarness(outputFile: string): string {
  const harness = readAhLibAsset('review-agents', 'Shared-Review-Harness.md');
  return stripLeadingFrontMatter(harness.split('${output_file}').join(outputFile)).trim();
}

/**
 * Compose a reviewer prompt the way `ah review` composes one.
 *
 * `composeReviewerPrompt` (`./review-prompts.ts`, ported from
 * `build_reviewer_prompt_with_context` in the retired Rust `ah review`) joins
 * `Shared-Review-Harness.md` (with `${output_file}` substituted) to the
 * per-reviewer ROLE prompt, and the harness ends with the heading
 * "SPECIFIC INSTRUCTIONS FOR YOUR ROLE" that the role prompt fills in. This is
 * the same join, from the milestone loop's side, through the same
 * {@link renderSharedReviewHarness}.
 *
 * It exists so that a milestone reviewer and an `ah review` reviewer read ONE
 * contract. They used to read two: `workflows/milestone-execution/review.md`
 * asked for a JSON verdict listing `blocking` findings and said nothing about
 * fixing, while the harness on the same repository is an explicit "Fix-First"
 * loop that verifies, fixes, tests and commits. Two prompts describing one job
 * differently is the duplicated-rule defect this campaign keeps closing (M15,
 * M16, M21, M25, M26, M30), and the visible cost was a review round whose
 * findings nobody applied.
 *
 * The role prompt is passed in already rendered, because what a milestone
 * reviewer is looking for — the lens, the plan, the deliverables — is the
 * loop's to fill in; the protocol, the schema and the safety limits are the
 * harness's and are not restated here.
 *
 * The document's YAML front matter is dropped, and that is load-bearing rather
 * than tidy. A loop's prompt travels to the agent as an argv POSITIONAL, and a
 * prompt whose first line is `---` is an argument that starts with `--`: every
 * agent launcher rejected it at parse time and the reviewer session died before
 * it ever spoke to a model. (`ah review` never hit this because it writes its
 * prompts to a file.) `title:`/`status:`/`last_updated:` are metadata about the
 * document anyway, and were never part of what a reviewer is being told.
 */
export function renderReviewHarness(outputFile: string, rolePrompt: string): string {
  return `${renderSharedReviewHarness(outputFile)}\n\n${rolePrompt.trimStart()}`;
}

/**
 * Concatenate a context directory into a prompt section.
 *
 * Used to thread an `ah research` feature catalog or an `ah spec` suite into a
 * downstream generation prompt. Files are read in sorted order so the same
 * directory always renders the same prompt; `maxBytes` bounds the section so a
 * large suite degrades into a truncated context rather than an unusable one.
 */
export function readContextDir(
  dir: string | undefined,
  options: { extensions?: string[]; maxBytes?: number } = {},
): string {
  if (!dir) return '';
  const root = path.resolve(dir);
  if (!fs.existsSync(root)) {
    throw new Error(`Context directory not found: ${root}`);
  }

  const extensions = options.extensions ?? ['.md', '.org'];
  const maxBytes = options.maxBytes ?? 512 * 1024;

  const files = fs
    .readdirSync(root, { withFileTypes: true })
    .filter(entry => entry.isFile() && extensions.includes(path.extname(entry.name)))
    .map(entry => entry.name)
    .sort();

  const sections: string[] = [];
  let used = 0;
  for (const name of files) {
    const content = fs.readFileSync(path.join(root, name), 'utf8');
    if (used + content.length > maxBytes) {
      sections.push(`\n### ${name}\n\n(omitted: context budget reached)`);
      break;
    }
    used += content.length;
    sections.push(`\n### ${name}\n\n${content}`);
  }

  return sections.join('\n');
}

/**
 * Locate the durable refinement ledger.
 *
 * Mirrors the Rust `refinement_ledger_path`: the ledger lives in the
 * domain's directory alongside — not inside — the spec/features output
 * directory, so `specs/my-project/` is tracked by
 * `specs/.spec-refinement/my-project.milestones.org`.
 *
 * The two directories this can be derived from are DIFFERENT ones, and
 * conflating them is the divergence M9 recorded:
 *
 * - `outputDir` is the PROJECT directory — the one named after the project —
 *   exactly as the Rust function's `output_dir` parameter is, and the parent
 *   is taken from it. `enforcePlanGate` holds one of these.
 * - `projectsDir` is the projects-PARENT (`specs`), which is what the loop
 *   entry scripts carry in `--output-dir`, because that is what `ah spec new`
 *   / `ah spec refine` were given. It is used as-is, with NO parent step.
 *
 * Reading the second as the first is what rooted a derived ledger one level
 * too high, at `<repo>/.spec-refinement/` rather than the
 * `specs/.spec-refinement/` the native `refinement_ledger_path` and every
 * routed `--ledger-root` agree on. Naming the two inputs separately is what
 * stops the next caller from having to remember which one it holds.
 */
export function getLedgerPath(
  projectName: string,
  options: {
    outputDir?: string;
    projectsDir?: string;
    ledgerRoot?: string;
    domain?: RefinementDomain;
  } = {},
): string {
  const domain = options.domain ?? 'spec';
  if (options.ledgerRoot) {
    return path.join(options.ledgerRoot, `${projectName}.milestones.org`);
  }
  const root = options.projectsDir
    ? path.resolve(options.projectsDir)
    : options.outputDir
      ? path.dirname(path.resolve(options.outputDir))
      : process.cwd();
  return path.join(root, ledgerDirForDomain(domain), `${projectName}.milestones.org`);
}

/**
 * The DOMAIN-SPECIFIC half of a refinement round's prompt.
 *
 * The rest of `workflows/spec-refinement/*.md` is the round's shared contract —
 * the output shape, the schema warning that makes an unreadable verdict
 * unreadable, the "do not edit" rule that keeps reviewers independent. What
 * genuinely differs per domain is what the reviewer is looking FOR: a soundness
 * gap, a missing feature, or a coherence gap. Those three framings live in
 * `workflows/refinement-domains/<domain>/`, one small file each, and are
 * substituted into the shared templates as `{{DOMAIN_FRAMING}}`.
 *
 * Splitting it this way rather than forking the templates per domain is
 * deliberate: three copies of the triage contract would be three places to fix
 * the next time the declared shape changes, which is the duplicated-rule defect
 * this campaign has spent five milestones removing.
 *
 * There is no fallback. An unknown domain never gets here (see
 * {@link refinementDomainFromArgs}) and a domain whose framing file is missing
 * fails loudly in `readAhLibAsset` rather than reviewing against nothing.
 */
export function domainFraming(domain: RefinementDomain, template: 'review' | 'triage'): string {
  return readAhLibAsset('workflows', 'refinement-domains', domain, `${template}.md`).trimEnd();
}

/**
 * The domain a refinement loop is running, read from `--domain`.
 *
 * REQUIRED, with no fallback. The three domains share one engine — the round,
 * the guardrails, the triage and the convergence gate are identical, and only
 * the ledger path, the column vocabulary and the reviewer's framing differ.
 * That is exactly why the domain cannot be guessed: a loop that assumed `spec`
 * would review a milestone plan against a spec's framing and record the result
 * in `.spec-refinement/` while the operator watched `.plan-refinement/`, and
 * every visible signal would say the campaign was healthy.
 *
 * Each workflow router states its own domain when it emits the run-script
 * (`ah exec research refine` -> `--domain=research`), so this is never
 * something an operator has to remember; it is the router naming itself.
 */
export function refinementDomainFromArgs(args: ParsedArgs): RefinementDomain {
  return parseRefinementDomain(flagOptional(args, 'domain'));
}

/**
 * The ledger arguments every refinement loop script accepts.
 *
 * `--output-dir` is passed as `projectsDir`, NOT as `outputDir`, and that is
 * the fix for a divergence M9 recorded. This function used to hand the flag
 * over as `outputDir`, which made {@link getLedgerPath} take its parent — but
 * what a loop script receives in `--output-dir` is already the projects-parent
 * (`specs`), because that is what `ah spec new` / `ah spec refine` were given
 * and what they forward. The derived root was therefore one directory level
 * above the native `refinement_ledger_path`'s, and the only reason no campaign
 * ever wrote a ledger nobody later read is that every routed emitter also
 * passes `--ledger-root` explicitly (`ah spec refine`, `ah spec consolidate`,
 * `ah spec status` and the `ah spec new --deep` handoff, all unconditional in
 * `spec.rs`) and so never reached the derivation at all.
 *
 * `--ledger-root` still wins when present. What changed is that the fallback
 * now lands in the same place the override does, so a caller that forgets the
 * flag gets the right ledger rather than a silently orphaned one.
 */
export function ledgerPathFromArgs(args: ParsedArgs, domain: RefinementDomain): string {
  const projectName = flagString(args, 'project-name', 'unknown');
  return getLedgerPath(projectName, {
    projectsDir: flagOptional(args, 'output-dir'),
    ledgerRoot: flagOptional(args, 'ledger-root'),
    domain,
  });
}

/**
 * Run a loop's body with standardized failure reporting.
 *
 * A rejected body exits non-zero so `ah exec` reports the failure instead of
 * treating the workflow as having succeeded.
 */
export function runLoop(name: string, fn: () => Promise<void> | void): void {
  const fail = (err: unknown): never => {
    console.error(`Error in ${name}:`, err instanceof Error ? err.message : err);
    process.exit(1);
  };

  try {
    const result = fn();
    if (result instanceof Promise) {
      result.catch(fail);
    }
  } catch (err) {
    fail(err);
  }
}

/**
 * Emit a block the workflow engine prints verbatim (used by `--dry-run`).
 *
 * The engine's default banner names an AGENTIC DRIVER PROMPT, which is right for
 * a supervising campaign and wrong for every other mode. A loop that renders
 * something else says so by passing its own label — a preview that mislabels
 * which prompt it is showing is worse than no preview, because an operator tunes
 * the wrong template.
 */
export function emitDryRunPrompt(prompt: string, label?: string): void {
  console.log(label ? `@dry-run-prompt ---- BEGIN ${label} ----` : '@dry-run-prompt');
  console.log(prompt);
  console.log(label ? `@end-dry-run-prompt ---- END ${label} ----` : '@end-dry-run-prompt');
}

/**
 * Yield control to another loop script.
 *
 * A loop that hands off — `ah spec new --deep` chaining into the refinement
 * campaign — emits this rather than having the Rust front-end run two
 * invocations. The handoff is part of what the mode *means*, so it belongs
 * beside the mode's other decisions where an operator can change it, and the
 * arguments it passes are derived once here rather than mirrored in Rust.
 */
export function emitRunScript(scriptPath: string, args: string[] = []): void {
  console.log(`@run-script ${[scriptPath, ...args.map(quoteArg)].join(' ')}`);
}

/** When the relaunch watchdog may treat an unclean supervisor exit as done. */
export type SupervisorCompletionProbe =
  | { kind: 'none' }
  | { kind: 'refinement-ledger'; path: string };

/** The launch request `@launch-supervisor` carries. */
export interface SupervisorLaunchRequest {
  agent: string;
  model?: string;
  workingCopy?: string;
  pinAgent?: boolean;
  workspace: string;
  campaignLabel: string;
  promptFile: string;
  maxRelaunches?: number;
  autoAnswer?: string[];
  remoteServer?: string;
  completionProbe?: SupervisorCompletionProbe;
}

/**
 * Hand a rendered driver prompt back to `ah` to be run as a supervising agent.
 *
 * The loop owns the campaign's *contract*: which playbook the supervisor gets,
 * how its variables are filled in, and — through `completionProbe` — what the
 * mode means by "done". `ah` owns process supervision: the shared campaign REST
 * server, working-copy isolation, the agent pin, the consent boundary, and the
 * relaunch watchdog that resumes a crashed supervisor off the durable ledger.
 *
 * The split is deliberate. Re-implementing the watchdog here would put the
 * decision "relaunch or not" in two places, and a supervisor relaunched when it
 * should not be silently burns a campaign's budget re-doing converged work.
 *
 * The request travels as a file because the directive is one line of stdout and
 * a driver playbook is thousands of characters.
 */
export function emitLaunchSupervisor(request: SupervisorLaunchRequest): void {
  const dir = path.join(request.workspace, '.ah');
  fs.mkdirSync(dir, { recursive: true });
  const requestFile = path.join(dir, `supervisor-launch.${process.pid}.json`);
  fs.writeFileSync(requestFile, JSON.stringify(request, null, 2));
  console.log(`@launch-supervisor ${requestFile}`);
}

/** Write a driver prompt where the supervisor launch can pick it up. */
export function writeSupervisorPrompt(workspace: string, prompt: string): string {
  const dir = path.join(workspace, '.ah');
  fs.mkdirSync(dir, { recursive: true });
  const promptFile = path.join(dir, `supervisor-launch.${process.pid}.prompt.md`);
  fs.writeFileSync(promptFile, prompt);
  return promptFile;
}
