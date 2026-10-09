/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * How a milestone review ROUND is executed, given the working copy it runs in.
 *
 * `specs/Long-Horizon-Task-Execution.md` §"Workspace Isolation for
 * Concurrent Reviews" states the rule this module implements, and states it in
 * two halves that have to travel together:
 *
 * > In-place review defaults to one active reviewer session. A user may
 * > explicitly set concurrency above one for in-place review, but the
 * > orchestrator must treat that as a deliberate shared-checkout mode because
 * > reviewers can race on files and tests.
 *
 * > When a provider exposes cheap branching, take one snapshot and prepare one
 * > reviewer workspace from that snapshot … Each reviewer works in their own
 * > branch or prepared workspace, and their changes are merged after
 * > completion.
 *
 * The halves are one rule because the ORDER matters. Milestone reviewers now
 * fix what they find (`ah-lib/review-agents/Shared-Review-Harness.md`, the
 * "Fix-First" loop), and reviewers that fix in one shared checkout corrupt each
 * other. So "reviewers do not edit the tree" is not a property of review — it
 * is a consequence of the in-place default, and the moment isolation is
 * selected it stops holding and stops needing to.
 *
 * ## Isolation is where the process STARTS, not what its prompt says
 *
 * M33 built the isolated path and left this half advisory: it prepared a
 * workspace through `ah branch create` and then TOLD the reviewer where that
 * workspace was. Separation therefore held only for a reviewer that read its
 * briefing and obeyed it, which is not separation — a reviewer that ignored the
 * paragraph, or was talked out of it, was still sitting in the campaign's own
 * checkout beside its siblings.
 *
 * M33 recorded the cause as a missing per-session workspace field on
 * `POST /api/v1/tasks/{id}/sub-sessions`. That was true of that one endpoint
 * then — it resolved every sub-session's workspace to `task.workspace_path` —
 * and has since been closed: a `spawnSession` request may now name a
 * `workspace` (`{ workingCopy }` for one the daemon provisions, `{ sameAs }`
 * for a predecessor's, `{ path }`), which is how `ah review`'s reviewers get
 * theirs (below). It was never true of the contract, and the milestone round
 * still uses the endpoint that pins a whole round to ONE snapshot:
 * `POST /api/v1/sessions/{id}/branch` (`handlers/sessions.rs`,
 * `create_session_branch_from_request`):
 *
 * 1. `resolve_branch_snapshot` resolves the snapshot from a NAMED PARENT
 *    session, refusing a snapshot that belongs to any other session;
 * 2. `child_workspace_path` computes a DISTINCT workspace for the child;
 * 3. `materialize_snapshot` restores the snapshot into it;
 * 4. `create_branch` records the AgentHarborFS branch —
 *
 * all while the child session record is being created, so the session's
 * `workspace.mount_path` IS the child workspace and the executor launches the
 * agent there (`executor.rs` starts a queued session in
 * `session.workspace.mount_path`). The reviewer does not have to agree to be
 * isolated.
 *
 * So {@link reviewerWorkspaceBriefing} survives only as ORIENTATION. It tells a
 * reviewer what is true of the tree it already woke up in; it hands out no path
 * to go to, because a path in a prompt is a path a reviewer can ignore.
 *
 * ## Nothing here re-implements a snapshot, a branch or a merge
 *
 * | step               | owner                                                |
 * |--------------------|------------------------------------------------------|
 * | one snapshot       | `ah --json snapshot create --workspace-path … --session …` |
 * | one workspace each | `launchReviewerSession` → `sdk.branchSession(parentSessionId, { snapshotId })` |
 * | collect the fixes  | `git fetch <reviewer workspace> HEAD:refs/heads/…`   |
 * | merge them all     | `ah review merge <run-dir>`                          |
 * | release the branch | `ah --json branch delete <branch-id>`                |
 *
 * `ah review merge` reads `parallel-reviewers.json` from the run directory and
 * merges every entry's `taskBranch` into `ah-review/<run-id>` off the single
 * recorded `baseCommit` (`crates/ah-cli/src/review/merge.rs`
 * `merge_review_branches_from_targets`). Writing that manifest is therefore
 * the whole of this module's merge implementation — a second `git merge` loop
 * here would be the eighth copy of a rule this campaign has spent seven
 * milestones reducing to one.
 *
 * ## Shared with `ah review`'s own loop
 *
 * `ah review changes|codebase` is an ah-lib loop too (`review-fan-out.ts`),
 * and the decisions the two loops share live HERE, once: how `--working-copy`
 * and `--jobs` resolve into a concurrency ({@link resolveReviewExecution}), how
 * a reviewer's commits are collected into the caller's repository
 * ({@link collectBranches}), the run manifest `ah review merge` and
 * `ah review cleanup` read ({@link writeRunManifest}), and how a reviewer's
 * report is archived out of a workspace that is about to be destroyed
 * ({@link archiveReviewReports}). There is no second implementation of any of
 * them in Rust: `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
 * M2 deleted the Rust loop body that had drifted from this one.
 *
 * ### Why the collect step exists, and why it is not a second merge
 *
 * `materialize_snapshot` is a recursive COPY into a fresh directory, so a
 * branched reviewer's workspace has its own git object store. Its fix commits
 * are real commits in a real repository that the campaign's repository has
 * never heard of, and `merge_review_branches` merges LOCAL branch names. One
 * `git fetch <workspace> HEAD:refs/heads/<taskBranch>` makes the reviewer's
 * branch EXIST in the campaign repository, which is exactly the scope of this
 * milestone — how the branches come to exist — and leaves the merge algorithm
 * where it is. It is `HEAD:` rather than a branch name because the child was
 * materialised from a snapshot rather than checked out by us, so what the
 * reviewer committed onto is the child's business; where those commits land in
 * the campaign repository is ours.
 *
 * ## A branched reviewer is INSIDE the campaign's envelope (M35)
 *
 * M34 left a named blocker here: `SessionBranchRequest` was
 * `{snapshotId, momentId, name, injectedMessage}` and the handler took no
 * admission lock and consulted no budget, so a branched reviewer ran
 * `parent.session.agent` and spent outside the task's ceiling. Both are closed,
 * and closed at the SERVER rather than by convention here — the request now
 * carries `role` and `agent`, and a caller holding a task-scoped SDK token is
 * routed through the same per-task admission lock and spend check
 * `spawnSession` uses (`handlers/sessions.rs`, `resolve_branch_envelope`).
 *
 * Two consequences for this module, both deliberate:
 *
 * 1. {@link PrepareReviewRoundOptions.agent} is REQUIRED. A branch that names
 *    no agent is refused rather than inheriting its parent's, because
 *    inheriting is a default wearing a different name — and a loop whose
 *    `--agent` differed from its task's would otherwise have reviewed as the
 *    TASK's agent with nothing in any report able to say so.
 * 2. A round can now be REFUSED for want of budget, with `429`. That is not a
 *    regression: it is the campaign's declared ceiling reaching the reviewers
 *    it always covered on paper. The existing fallback handles it the same way
 *    it handles any branch failure — reclaim what was prepared and review
 *    sequentially in place.
 *
 * ## Why the snapshot is still taken through the CLI
 *
 * `POST /sessions/{id}/branch` requires a `snapshotId` (or a `momentId` that
 * resolves to one) belonging to the parent session, and the SDK surface has no
 * route that CREATES or LISTS a session's snapshots: `crates/ah-rest-server/
 * src/sdk_auth.rs`'s session allowlist is `{/events, /result, /pause, /resume,
 * /stop, /branch, DELETE}`. So `ah snapshot create --session <parent>` is not a
 * second way to do what `branchSession` does — it is the only way to obtain the
 * input `branchSession` demands, and it runs ONCE per round rather than once
 * per reviewer. `ah branch create`, which WAS a second way to prepare a
 * reviewer workspace, is retired from this loop.
 */

import * as fs from 'fs';
import * as path from 'path';
import { spawnSync } from 'child_process';
import { sdk, type SpawnSessionRequest } from '@agent-harbor/sdk';
import { runAh } from './ask.js';
import { spawnOrigin, withRecordedParentage, type SpawnOrigin } from './spawn-parentage.js';
import { SessionFailedError, waitForSession } from './utils.js';

/** Working-copy modes that mean "give this reviewer its own workspace". */
export const ISOLATED_WORKING_COPIES = ['auto', 'isolated', 'worktree', 'cow-overlay'];

/** How a review round runs, once `--working-copy` has been consulted. */
export interface ReviewExecution {
  /** The mode as the operator spelled it. */
  workingCopy: string;
  /** Reviewer sessions that may be active at the same time. */
  concurrency: number;
  /** Whether each reviewer gets its own workspace branched from one snapshot. */
  isolated: boolean;
  /**
   * True when the operator explicitly raised concurrency above one for an
   * in-place review. The spec calls this "a deliberate shared-checkout mode";
   * the loop says so out loud rather than letting it look like the default.
   */
  sharedCheckout: boolean;
}

/**
 * Resolve `--working-copy` (and an explicit job count) into a plan.
 *
 * The ONE answer to "how many reviewers may touch this checkout at once":
 * `ah review` (`review-fan-out.ts`, `--jobs`) and `ah implement`'s review round
 * (`--review-jobs`) are the same decision about the same repository. This was
 * a port of `resolve_review_execution` in the Rust `ah review`; since that loop
 * body moved here it is the only implementation left.
 *
 * - in-place, no job count → ONE active reviewer. Sequential is not a
 *   performance choice here; it is what makes fix-first safe, and it is also
 *   what lets each reviewer see the previous one's fixes.
 * - in-place, an explicit job count N → N, flagged as a shared checkout.
 * - isolated, no job count → all of them, because they no longer share —
 *   capped by `agentCap` when the agent's launcher declares one (Claude's
 *   bundled client turns upstream 429s into "ConnectionRefused" once a host
 *   runs too many sessions at once). An explicit job count bypasses the cap.
 * - an explicit job count above the reviewer count is capped to it.
 */
export function resolveReviewExecution(
  workingCopy: string,
  reviewerCount: number,
  jobs?: number,
  agentCap?: number | null,
): ReviewExecution {
  const mode = (workingCopy || 'in-place').trim().toLowerCase();
  const isolated = ISOLATED_WORKING_COPIES.includes(mode);
  const reviewers = Math.max(1, reviewerCount);

  if (jobs !== undefined) {
    if (!Number.isFinite(jobs) || jobs < 1) {
      throw new Error(`--review-jobs must be at least 1, got ${jobs}`);
    }
    const concurrency = Math.min(Math.floor(jobs), reviewers);
    return {
      workingCopy: mode,
      concurrency,
      isolated,
      sharedCheckout: !isolated && concurrency > 1,
    };
  }

  const cap = typeof agentCap === 'number' && agentCap >= 1 ? Math.floor(agentCap) : reviewers;
  return {
    workingCopy: mode,
    concurrency: isolated ? Math.max(1, Math.min(reviewers, cap)) : 1,
    isolated,
    sharedCheckout: false,
  };
}

/** One reviewer's own session, and the workspace its session record names. */
export interface ReviewerWorkspace {
  /** 1-based reviewer index, and the name `ah review merge` reports it under. */
  reviewer: string;
  /** The branched reviewer session. It is already running when this exists. */
  sessionId: string;
  /**
   * Where this reviewer's copy of the tree is, AS ITS SESSION RECORD SAYS.
   *
   * Read from `branchSession`'s `workspaceMount` — the same string the server
   * wrote into the child session's `workspace.mount_path` — and never from the
   * prompt. The distinction is the milestone: a path the loop chose and told
   * the reviewer about is advisory, and a path the server started the process
   * in is not.
   */
  execPath: string;
  /** The git branch this reviewer's fix commits are collected onto. */
  taskBranch: string;
  /** The snapshot THIS branch recorded. Every reviewer's must be the same one. */
  snapshotId: string;
  /** The AgentHarborFS branch backing the child session. */
  branchId?: string;
  workingCopy?: string;
  provider?: string;
  cleanupToken?: string;
  /** Where this reviewer writes its report. */
  reportFile: string;
}

/** The single snapshot a round's reviewers were all branched from. */
export interface PreparedReviewRound {
  /** The run directory `ah review merge` / `ah review cleanup` are given. */
  runDir: string;
  /** The snapshot every workspace came from. */
  snapshotId: string | null;
  /** The commit all reviewer branches share, recorded in the manifest. */
  baseCommit: string;
  /** The campaign checkout the reviewers were branched from. */
  workspace: string;
  workspaces: ReviewerWorkspace[];
}

function parseJson(label: string, stdout: string): Record<string, unknown> {
  const start = stdout.indexOf('{');
  if (start < 0) {
    throw new Error(`${label} printed no JSON object:\n${stdout}`);
  }
  return JSON.parse(stdout.slice(start)) as Record<string, unknown>;
}

/** `git` in a directory, resolving to trimmed stdout or throwing. */
function git(cwd: string, args: string[]): string {
  const result = spawnSync('git', ['-C', cwd, ...args], { encoding: 'utf8' });
  if (result.error) {
    throw new Error(`failed to run \`git ${args.join(' ')}\`: ${result.error.message}`);
  }
  if (result.status !== 0) {
    throw new Error(`\`git ${args.join(' ')}\` exited ${result.status}: ${result.stderr?.trim()}`);
  }
  return (result.stdout ?? '').trim();
}

/**
 * The parent session every reviewer of this round is branched from.
 *
 * `POST /sessions/{id}/branch` needs a session id, and the one that is correct
 * rather than merely available is the task's ROOT session: it is the session
 * whose workspace IS the task's workspace, so the snapshot taken from the
 * campaign checkout belongs to it and `resolve_branch_snapshot` will accept it.
 * `GET /tasks/{id}/sessions` labels it `startup`
 * (`handlers/tasks.rs`, `task_session_response_role`).
 *
 * Falls back to the first session the task reports, because a task created
 * before the `startup` label existed still has a root session and it is still
 * first. Returns `null` rather than throwing when there is none — the caller's
 * answer to "no isolation" is sequential in-place review, not a dead campaign.
 */
async function parentSessionForBranching(): Promise<string | null> {
  const listed = (await sdk.readTaskSessions()) as {
    sessions?: Array<{ id?: string; role?: string }>;
  };
  const sessions = Array.isArray(listed?.sessions) ? listed.sessions : [];
  const startup = sessions.find(session => session.role === 'startup' && session.id);
  const candidate = startup ?? sessions.find(session => session.id);
  return candidate?.id ?? null;
}

/**
 * One entry of `parallel-reviewers.json`, the run manifest `ah review merge`,
 * `ah review cleanup` and `ah review cleanup-orphans` read.
 *
 * Field names are the ones those commands parse
 * (`crates/ah-cli/src/review/cleanup.rs`, `ReviewWorkspaceCleanupTarget`, and
 * `crates/ah-cli/src/review/merge.rs`, `merge_review_branches_from_targets`); this is a cross-language contract,
 * so it is written from the shape that side reads rather than from a shape
 * invented here. `loopMode` is a run-level fact on every entry, because the
 * manifest is an array and an outcome must be attributable to the `--loop`
 * mode that produced it after the fact.
 *
 * A reviewer's credential projection is deliberately NOT a field: the
 * manifest is a public run artifact, and nothing reading it needs to know
 * where a credential was staged.
 */
export interface ReviewManifestEntry {
  reviewer: string;
  workspace: string;
  cleanupToken: string | null;
  workingCopy: string | null;
  provider: string | null;
  taskBranch: string | null;
  baseCommit: string | null;
  reportFile: string;
  promptFile?: string;
  promptArchiveFile?: string;
  reportArchiveFile?: string;
  remotePatchFile?: string | null;
  statusFile?: string;
  loopMode?: string;
}

/**
 * Write `contents` readable by its owner only.
 *
 * Run artifacts quote the repository under review and name workspaces and
 * branches, so they get the permissions every review artifact has always had
 * (`write_owner_only_file`): created 0600, and narrowed again if it already
 * existed wider. No-op on the permission bits where the platform has none.
 */
export function writeOwnerOnlyFile(file: string, contents: string): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  try {
    fs.chmodSync(file, 0o600);
  } catch {
    // Not there yet — created below with the right mode.
  }
  fs.writeFileSync(file, contents, { mode: 0o600 });
  try {
    fs.chmodSync(file, 0o600);
  } catch {
    // Platforms without POSIX permission bits.
  }
}

/** Write a run manifest, returning its path. */
export function writeRunManifest(runDir: string, entries: ReviewManifestEntry[]): string {
  const manifestPath = path.join(runDir, 'parallel-reviewers.json');
  writeOwnerOnlyFile(manifestPath, `${JSON.stringify(entries, null, 2)}\n`);
  return manifestPath;
}

/**
 * The manifest for a milestone review round.
 *
 * `cleanupToken` is `null` for a branched workspace and that is honest rather
 * than lazy: nothing in the LOCAL provider ledger owns that directory — the
 * server materialised it and the AgentHarborFS branch record owns it — so
 * `cleanup_review_workspaces` correctly skips it and {@link cleanupReviewRound}
 * releases the branch instead.
 */
export function writeReviewManifest(round: PreparedReviewRound): string {
  return writeRunManifest(
    round.runDir,
    round.workspaces.map(workspace => ({
      reviewer: workspace.reviewer,
      workspace: workspace.execPath,
      cleanupToken: workspace.cleanupToken ?? null,
      workingCopy: workspace.workingCopy ?? null,
      provider: workspace.provider ?? null,
      taskBranch: workspace.taskBranch,
      baseCommit: round.baseCommit,
      reportFile: workspace.reportFile,
    })),
  );
}

export interface PrepareReviewRoundOptions {
  /** The campaign's working copy — the tree the reviewers branch FROM. */
  workspace: string;
  /**
   * The agent every reviewer of this round runs — `--agent`, as the operator
   * spelled it.
   *
   * REQUIRED, and required for the same reason `spawnSession`'s reviewers name
   * it (M14): a branch that names no agent is REFUSED by the server rather than
   * resolved to its parent's (M35). Under M34 this argument did not exist and
   * the branched reviewers silently ran the TASK's agent — which agreed with
   * `--agent` for `ah implement` and would have disagreed the moment a loop
   * passed a different one, with nothing in any report able to say so.
   */
  agent: string;
  /** Where the manifest, prompts and reports for this round live. */
  runDir: string;
  /** `--working-copy`, already resolved. */
  workingCopy: string;
  /** A human-readable label for the snapshot (`review-M3-i1-r1`). */
  label: string;
  /** Where each reviewer writes its report, in reviewer order. */
  reportFiles: string[];
  /**
   * The prompt each reviewer runs, in reviewer order.
   *
   * Required HERE rather than after preparation because `branchSession` creates
   * the session and its prompt together — there is no second call that starts
   * an already-branched session, and there must not be: a workspace prepared in
   * one call and entered in another is the briefing shape all over again.
   */
  prompts: string[];
  /**
   * The session metadata each reviewer is launched with, in reviewer order —
   * the same metadata the caller gives a reviewer it launches in place, so a
   * reviewer's record reads the same whichever isolation it ran under. The
   * round's `label` is added to each.
   */
  metadata?: Array<Record<string, unknown>>;
}

/**
 * Take ONE snapshot, then branch one reviewer SESSION per reviewer from it.
 *
 * The snapshot is taken BEFORE any reviewer starts and is taken exactly once,
 * which is the property that makes the round comparable: N reviewers reviewing
 * N different trees are not N reviews of one milestone. Every `branchSession`
 * names that same snapshot id, and the id each child records is asserted rather
 * than assumed — a server that resolved a different snapshot per child would
 * produce exactly the round this rule exists to prevent.
 *
 * Each reviewer is launched by the one reviewer launch
 * ({@link launchReviewerSession}, `branch` isolation), which shapes its request
 * and checks what the server recorded. The reviewers are RUNNING when this
 * returns: `branchSession` creates the child session queued, and the executor
 * starts it in its own workspace; the caller's job is to wait
 * ({@link awaitBranchedReviewers}), not to launch.
 *
 * Returns `null` when isolation could not be arranged. That is a deliberate
 * signal rather than an exception: the caller's answer to "no isolation" is to
 * fall back to SEQUENTIAL in-place review, never to concurrent shared-checkout
 * review, and an exception here would have thrown away a round that can still
 * run correctly, just more slowly.
 */
export async function prepareReviewRound(
  options: PrepareReviewRoundOptions,
): Promise<PreparedReviewRound | null> {
  const { workspace, agent, runDir, workingCopy, label, reportFiles, prompts, metadata } = options;
  if (!agent || !agent.trim()) {
    // Refused HERE as well as at the server, because the server's refusal
    // arrives after the round's one snapshot has already been taken and the
    // caller's answer to a failed branch is to fall back to sequential in-place
    // review — which would silently turn "nobody named an agent" into "the
    // isolation feature does not work".
    throw new Error(
      'an isolated review round must name the agent its reviewers run: a branched session ' +
        "that names none is refused rather than inheriting its parent's",
    );
  }

  let baseCommit: string;
  try {
    baseCommit = git(workspace, ['rev-parse', 'HEAD']);
  } catch (err) {
    console.warn(
      `  !! isolated review needs a git base commit in ${workspace}: ${(err as Error).message}`,
    );
    return null;
  }

  let parentSessionId: string | null = null;
  try {
    parentSessionId = await parentSessionForBranching();
  } catch (err) {
    console.warn(`  !! could not read the task's sessions: ${(err as Error).message}`);
  }
  if (!parentSessionId) {
    console.warn('  !! no parent session to branch reviewers from; reviewing in place instead');
    return null;
  }

  // ONE snapshot for the whole round, and it must belong to the parent session:
  // `resolve_branch_snapshot` refuses a snapshot whose `session_id` is anything
  // else, which is the server's own statement that a branch is a fork of a
  // session rather than of a directory.
  let snapshotId: string | null = null;
  try {
    const created = parseJson(
      'ah snapshot create',
      await runAh([
        '--json',
        'snapshot',
        'create',
        '--workspace-path',
        workspace,
        '--session',
        parentSessionId,
        '--name',
        label,
      ]),
    );
    const id = created.id ?? created.snapshotId ?? created.snapshot_id;
    snapshotId = typeof id === 'string' && id ? id : null;
  } catch (err) {
    console.warn(`  !! no shared base snapshot (${(err as Error).message})`);
  }
  if (!snapshotId) {
    // Unlike M33's CLI path there is no per-reviewer fallback to fall to:
    // `branchSession` requires a snapshot, so a round without one is a round
    // that reviews in place, sequentially.
    console.warn('  !! `ah snapshot create` returned no snapshot id; reviewing in place instead');
    return null;
  }

  const workspaces: ReviewerWorkspace[] = [];
  const round = (): PreparedReviewRound => ({
    runDir,
    snapshotId,
    baseCommit,
    workspace,
    workspaces,
  });

  for (const [index, reportFile] of reportFiles.entries()) {
    const reviewer = `reviewer-${index + 1}`;
    const taskBranch = `${label}-${reviewer}`;
    try {
      // The one reviewer launch every loop uses (`launchReviewerSession`,
      // below), in its `branch` isolation: role, agent and metadata are shaped
      // there, and the workspace and recorded snapshot are checked there.
      const session = await launchReviewerSession(
        {
          reviewer,
          prompt: prompts[index],
          agent,
          metadata: { ...(metadata?.[index] ?? { reviewer: index + 1 }), label },
          branch: taskBranch,
        },
        { kind: 'branch', parentSessionId, snapshotId, workingCopy },
        workspace,
      );
      workspaces.push({
        reviewer,
        sessionId: session.sessionId,
        execPath: session.execPath,
        taskBranch,
        snapshotId: session.snapshotId ?? snapshotId,
        ...(session.branchId ? { branchId: session.branchId } : {}),
        workingCopy: session.workingCopy,
        provider: session.provider,
        reportFile,
      });
    } catch (err) {
      console.warn(`  !! could not branch ${reviewer}'s session: ${(err as Error).message}`);
      // A round with SOME reviewers isolated and others sharing the campaign
      // checkout is the worst of both: the sharing ones still race, and nothing
      // in the report says which were which. Reclaim what was prepared and let
      // the caller run the whole round sequentially in place.
      await cleanupReviewRound(round());
      return null;
    }
  }

  const prepared = round();
  writeReviewManifest(prepared);
  return prepared;
}

/**
 * Wait for every branched reviewer session to finish, through the one reviewer
 * wait (`awaitReviewerSession`). Throws the first failure as soon as it
 * happens, as the milestone round has always had it: a reviewer session that
 * failed fails the round.
 */
export async function awaitBranchedReviewers(
  round: PreparedReviewRound,
  timeoutMs?: number,
): Promise<void> {
  await Promise.all(
    round.workspaces.map(async workspace => {
      const outcome = await awaitReviewerSession(workspace, timeoutMs);
      if (!outcome.ok) throw new Error(outcome.error);
    }),
  );
}

/** One reviewer whose work may need collecting. */
export interface CollectionTarget {
  /** The reviewer's role name, for the failure an operator reads. */
  reviewer: string;
  /** Where the reviewer actually worked. May be a separate git object store. */
  execPath: string;
  /**
   * The branch its commits are collected onto, or nothing for an execution
   * mode that never had one of its own (in-place, a remote sandbox).
   */
  taskBranch?: string | null;
}

/** Why one reviewer's work could not be brought into the caller's repository. */
export interface CollectionFailure {
  reviewer: string;
  /** The workspace holding the only copy — the one thing that makes it recoverable. */
  execPath: string;
  detail: string;
}

/** What collection achieved, per reviewer. */
export interface CollectionReport {
  collected: string[];
  failures: CollectionFailure[];
}

/**
 * One operator-facing message naming every reviewer that was left behind and
 * the workspace its commits are still in, or nothing when none was.
 */
export function collectionFailureDetail(report: CollectionReport): string | undefined {
  if (report.failures.length === 0) return undefined;
  return report.failures
    .map(
      failure =>
        `${failure.reviewer}'s branch was not collected from ${failure.execPath}: ${failure.detail}`,
    )
    .join('\n');
}

function realpathOr(target: string): string {
  try {
    return fs.realpathSync(target);
  } catch {
    return path.resolve(target);
  }
}

function tryGit(cwd: string, args: string[]): string | undefined {
  try {
    return git(cwd, args);
  } catch {
    return undefined;
  }
}

/**
 * Bring every reviewer's commits into `repo` as its task branch, before
 * anything can destroy the workspace holding them.
 *
 * A reviewer workspace may be a materialised COPY with its own `.git` — a
 * cow-overlay clone, an AgentHarborFS branch — so its fix commits are commits
 * the caller's repository has never seen. The narrowest git call that changes
 * that is `git fetch <workspace> HEAD:refs/heads/<taskBranch>`: it creates the
 * branch at the reviewer's HEAD and merges nothing; `ah review merge` still
 * owns merging. `HEAD:` rather than a branch name, because what the reviewer
 * committed onto is its business — a reviewer that committed on a detached
 * HEAD left its task branch at the base commit, and only its HEAD holds the
 * fix — while where the commits land in the caller's repository is ours.
 *
 * Deliberate properties, pinned by `ah-lib/tests/review-collection.test.ts`:
 *
 * - a reviewer that committed **nothing** is still collected — it fetches its
 *   own base commit, so its branch exists and merges as a no-op. A report that
 *   lists only the reviewers who happened to commit makes "no fixes" and "the
 *   fetch failed" the same observation;
 * - a failure for one reviewer does not abort the others, and is returned
 *   rather than warned about, so the run can fold it into its outcome — a
 *   warning in a log nobody reads is how the original loss stayed quiet;
 * - a reviewer that worked in the caller's own checkout has nothing to move,
 *   and one whose workspace shares the caller's object store (a `git
 *   worktree`) whose branch already IS its HEAD is collected without a fetch —
 *   an identity check, never a "did it commit anything?" check.
 */
export function collectBranches(repo: string, targets: CollectionTarget[]): CollectionReport {
  const report: CollectionReport = { collected: [], failures: [] };
  for (const target of targets) {
    const branch = (target.taskBranch ?? '').trim();
    if (!branch) continue;
    if (realpathOr(repo) === realpathOr(target.execPath)) {
      report.collected.push(target.reviewer);
      continue;
    }
    const head = tryGit(target.execPath, ['rev-parse', 'HEAD']);
    if (!head) {
      report.failures.push({
        reviewer: target.reviewer,
        execPath: target.execPath,
        detail:
          `could not read HEAD in ${target.execPath}; the workspace is gone or is not a git ` +
          'checkout, so anything it committed cannot be recovered from here',
      });
      continue;
    }
    const tip = tryGit(repo, ['rev-parse', '--verify', '--quiet', `refs/heads/${branch}^{commit}`]);
    if (tip === head) {
      report.collected.push(target.reviewer);
      continue;
    }
    const fetch = spawnSync(
      'git',
      ['-C', repo, 'fetch', '--no-tags', '--force', target.execPath, `HEAD:refs/heads/${branch}`],
      { encoding: 'utf8' },
    );
    if (fetch.error || fetch.status !== 0) {
      const why = fetch.error ? fetch.error.message : (fetch.stderr ?? '').trim();
      report.failures.push({
        reviewer: target.reviewer,
        execPath: target.execPath,
        detail: `git fetch ${target.execPath} HEAD:refs/heads/${branch} failed: ${why}`,
      });
      continue;
    }
    report.collected.push(target.reviewer);
  }
  return report;
}

/**
 * Bring each branched reviewer's commits into the campaign repository as its
 * branch ({@link collectBranches}), warning about any it could not reach.
 */
export async function collectReviewerBranches(
  round: PreparedReviewRound,
): Promise<CollectionReport> {
  const report = collectBranches(
    round.workspace,
    round.workspaces.map(workspace => ({
      reviewer: workspace.reviewer,
      execPath: workspace.execPath,
      taskBranch: workspace.taskBranch,
    })),
  );
  for (const failure of report.failures) {
    console.warn(
      `  !! could not collect ${failure.reviewer}'s branch from ${failure.execPath}: ` +
        failure.detail,
    );
  }
  return report;
}

/** What {@link archiveReviewReports} needs to know about one reviewer. */
export interface ArchivableReport {
  /** Where the reviewer wrote its report, inside its workspace. */
  outputFile: string;
  /** Where the run keeps it once the workspace is gone. */
  archivedOutputFile: string;
  /** The reviewer's workspace, whose HEAD names the commit the report is about. */
  execPath: string;
  taskBranch?: string | null;
  baseCommit?: string | null;
}

function nonEmpty(value: string | null | undefined): string | undefined {
  const trimmed = (value ?? '').trim();
  return trimmed ? trimmed : undefined;
}

/**
 * The archived form of one report: the reviewer's JSON, with the provenance a
 * reader needs once the workspace is gone filled in where the reviewer left it
 * missing or null — `branch` (the task branch), `commit` (the workspace's HEAD)
 * and `baseCommit`. A value the reviewer DID state is never overwritten, and a
 * report that is not a JSON object is archived byte for byte.
 */
export function enrichArchivedReport(raw: string, report: ArchivableReport): string {
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return raw;
  }
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return raw;
  const object = value as Record<string, unknown>;
  const missing = (key: string): boolean => object[key] === undefined || object[key] === null;
  let changed = false;
  const branch = nonEmpty(report.taskBranch);
  if (branch && missing('branch')) {
    object.branch = branch;
    changed = true;
  }
  if (missing('commit')) {
    const head = tryGit(report.execPath, ['rev-parse', 'HEAD']);
    if (head) {
      object.commit = head;
      changed = true;
    }
  }
  const base = nonEmpty(report.baseCommit);
  if (base && missing('baseCommit')) {
    object.baseCommit = base;
    changed = true;
  }
  return changed ? JSON.stringify(object, null, 2) : raw;
}

/**
 * Copy every reviewer's report out of its workspace into the run directory,
 * **before** the teardown destroys the workspace.
 *
 * A reviewer that wrote nothing has nothing archived — an archive that invents
 * a report would make "the reviewer reported" and "the reviewer never ran" the
 * same observation. Throws on the first report that cannot be archived; the
 * loop folds that into the run's outcome as the archive phase failing.
 */
export function archiveReviewReports(reports: ArchivableReport[]): void {
  for (const report of reports) {
    if (realpathOr(report.outputFile) === realpathOr(report.archivedOutputFile)) continue;
    if (!fs.existsSync(report.outputFile)) continue;
    let raw: string;
    try {
      raw = fs.readFileSync(report.outputFile, 'utf8');
    } catch (err) {
      throw new Error(
        `failed to read review report ${report.outputFile}: ${(err as Error).message}`,
      );
    }
    try {
      writeOwnerOnlyFile(report.archivedOutputFile, enrichArchivedReport(raw, report));
    } catch (err) {
      throw new Error(
        `failed to archive review report ${report.outputFile} to ${report.archivedOutputFile}: ` +
          (err as Error).message,
      );
    }
  }
}

/**
 * Merge every reviewer's fix branch, through the command that owns merging.
 *
 * `ah review merge <run-dir>` merges each manifest entry's `taskBranch` into
 * `ah-review/<run-id>` with `git merge --no-ff`, off the one `baseCommit` they
 * all branched from — so two reviewers that fixed different defects both land
 * and neither overwrites the other. On a conflict it stops with the
 * coordinator branch left in MERGING state, which is a report, not a silent
 * loss; the loop surfaces it and keeps working.
 */
export async function mergeReviewerBranches(round: PreparedReviewRound): Promise<string> {
  return runAh(['review', 'merge', round.runDir]);
}

/**
 * The branch `ah review merge` collects a round's reviewer branches onto.
 *
 * Mirrors `coordinator_branch_for_run` in `crates/ah-cli/src/review/merge.rs`: the
 * run directory's basename, under `ah-review/`. Derived rather than parsed out
 * of the command's prose so a change to the naming shows up as a failing merge
 * rather than as a campaign that quietly reviews nothing.
 */
export function coordinatorBranchFor(round: PreparedReviewRound): string {
  return `ah-review/${path.basename(round.runDir)}`;
}

/**
 * Bring the merged reviewer fixes back into the campaign's own checkout.
 *
 * This is the step `ah review`'s `--merge-policy on-pass` performs
 * (`apply_review_completion_policy`), not a second copy of the reviewer merge:
 * the reviewer branches were already collapsed onto the coordinator branch by
 * `ah review merge`, and what is left is one merge of one branch into the tree
 * the campaign is working in.
 *
 * Doing it is not optional bookkeeping. A round whose fixes stay on a branch
 * nobody merges is the same defect as a round whose findings nobody applies —
 * the next implementation iteration would re-do work that is already done, and
 * the milestone would be judged against a tree the reviewers never produced.
 *
 * Refuses rather than forces. A dirty campaign checkout or a conflicting merge
 * is reported with the branch name so an operator can land it by hand; a
 * `--force`, a `checkout -f` or a `merge -X ours` here would silently discard
 * either the reviewers' fixes or the implementer's uncommitted work.
 */
export async function landCoordinatorBranch(
  round: PreparedReviewRound,
  workspace: string,
): Promise<{ landed: boolean; detail: string }> {
  const branch = coordinatorBranchFor(round);
  try {
    git(workspace, ['rev-parse', '--verify', '--quiet', `refs/heads/${branch}`]);
  } catch {
    return { landed: false, detail: `no coordinator branch ${branch}; nothing to land` };
  }

  const dirty = git(workspace, ['status', '--porcelain']);
  if (dirty) {
    return {
      landed: false,
      detail:
        `the campaign checkout has uncommitted changes, so ${branch} was NOT merged. ` +
        `The reviewer fixes are on that branch; land them with \`git merge --no-ff ${branch}\`.`,
    };
  }

  try {
    git(workspace, ['merge', '--no-ff', '-m', `review: land ${branch}`, branch]);
    return { landed: true, detail: `merged ${branch} into the campaign checkout` };
  } catch (err) {
    // Leave the merge state for a human; aborting would look tidier and would
    // throw away the conflict evidence that says WHICH fix disagreed.
    return {
      landed: false,
      detail: `merging ${branch} failed: ${(err as Error).message}`,
    };
  }
}

/**
 * Reclaim the round's reviewer workspaces.
 *
 * Two commands because two things own resources here, and neither owns the
 * other's. `ah review cleanup` reads the manifest and reclaims anything the
 * LOCAL provider ledger owns (nothing, for a branched workspace) plus the
 * temporary review branches; `ah branch delete` releases the AgentHarborFS branch the
 * server created, which is what owns a materialised child workspace.
 */
export async function cleanupReviewRound(round: PreparedReviewRound): Promise<void> {
  if (round.workspaces.length === 0) return;
  writeReviewManifest(round);
  try {
    await runAh(['review', 'cleanup', round.runDir]);
  } catch (err) {
    // A leaked worktree is reclaimed by the reaper off the durable resource
    // ledger (`Task-Resource-Management.md`); losing the campaign over it
    // would be trading real work for bookkeeping.
    console.warn(`  !! could not reclaim reviewer workspaces: ${(err as Error).message}`);
  }
  for (const workspace of round.workspaces) {
    if (!workspace.branchId) continue;
    try {
      await runAh(['--json', 'branch', 'delete', workspace.branchId]);
    } catch (err) {
      console.warn(
        `  !! could not release ${workspace.reviewer}'s branch ${workspace.branchId}: ` +
          `${(err as Error).message}`,
      );
    }
  }
}

/**
 * The paragraph that orients a reviewer inside the tree it woke up in.
 *
 * NOT the isolation mechanism, and it names no path on purpose. Under M33 this
 * function rendered "your isolated workspace is `<path>` … you must not edit
 * any tree but this one", which made separation a request; the reviewer was in
 * fact started in the campaign's checkout beside its siblings, and the sentence
 * was the only thing standing between them. `branchSession` starts the process
 * in its own workspace, so what is left to say is what is TRUE of where the
 * reviewer already is — and a path here would only be a second, weaker source
 * of truth about it.
 *
 * Rendered for the isolated mode only. In-place reviewers get nothing extra,
 * because the harness's "your isolated workspace" is then the campaign's
 * checkout and a second, contradictory statement of where to work is precisely
 * the duplication this campaign keeps removing.
 */
export function reviewerWorkspaceBriefing(taskBranch: string): string {
  return [
    '## Your workspace',
    '',
    'You are ALREADY in your own workspace: this session was branched into a private copy of',
    'the tree and started there, so the checkout you are looking at is yours alone. Every',
    'other reviewer in this round was branched from the SAME snapshot into a workspace of its',
    'own, and none of you can reach another one. You do not need to go anywhere, and there is',
    'nowhere else to go.',
    '',
    'Work where you are: read, edit, test and `git commit` in this checkout. Your commits are',
    `collected onto the branch \`${taskBranch}\` and merged with every other reviewer's`,
    'afterwards, so a `fixes_applied` entry with no commit is lost work, not a fix.',
  ].join('\n');
}

// ---------------------------------------------------------------------------
// Reviewer sessions: the fan-out core `ah review` and the milestone round share
// ---------------------------------------------------------------------------
//
// Every reviewer either loop runs is a SESSION the daemon launches, through
// the orchestration SDK — never a process a loop starts itself. That is the
// property `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
// M2 exists for: `ah review` used to launch its reviewers, prepare their
// workspaces and run their recording daemon in a bespoke Rust side channel
// (`ah review step`), so there were two reviewer-launching implementations and
// the one the milestone loop did not use was free to drift from the SDK surface
// ah-lib demonstrates. Now there is ONE launch core, below, and both loops call
// it, with one of three isolation kinds (`ReviewerIsolation`):
//
// - `launchReviewerSession` launches one reviewer —
//   - `in-place`: `sdk.spawnSession` in the caller's checkout;
//   - `workspace`: `sdk.spawnSession` with `workspace: { workingCopy }`, in a
//     workspace of its own that the DAEMON provisions (the executor's own
//     `ah branch create` path, the same one a task with `--working-copy`
//     gets) — `ah review`'s isolated reviewers;
//   - `branch`: `sdk.branchSession` off one AgentHarborFS snapshot of a parent
//     session — the milestone round's isolated reviewers, every one of them
//     branched from the SAME snapshot (`prepareReviewRound` takes it, once);
// - `continueReviewerSession` relaunches a reviewer in the SAME tree, which is
//   how `ah review`'s schema gate nudges it;
// - `awaitReviewerSession` waits for one and reports, rather than throws, how
//   it ended, because a reviewer that failed is a verdict, not a crashed round
//   (`awaitBranchedReviewers` is the milestone round's fail-fast wrapper);
// - `runBounded` is the one answer to "how many at once".
//
// Whichever kind launched them, reviewers feed the same collection, manifest,
// merge and cleanup functions above.

/** Labels the daemon's executor records on a sub-session it provisioned a workspace for. */
export const WORKSPACE_LABELS = {
  state: 'ah.workspace.state',
  error: 'ah.workspace.error',
  path: 'ah.workspace.path',
  workingCopy: 'ah.workspace.workingCopy',
  provider: 'ah.workspace.provider',
  taskBranch: 'ah.workspace.taskBranch',
  baseCommit: 'ah.workspace.baseCommit',
  cleanupToken: 'ah.workspace.cleanupToken',
} as const;

/** Where each reviewer of a round works. */
export type ReviewerIsolation =
  /** In the caller's own checkout (one at a time, or deliberately shared). */
  | { kind: 'in-place' }
  /**
   * In a workspace of its own, provisioned by the daemon when the session
   * starts — `worktree`, `cow-overlay` or `isolated`, through `fsSnapshots`
   * when the operator named a provider.
   */
  | { kind: 'workspace'; workingCopy: string; fsSnapshots?: string }
  /**
   * In a workspace of its own, branched from ONE AgentHarborFS snapshot of a
   * parent session (`sdk.branchSession`): the milestone round's isolation,
   * where every reviewer must review the same tree. The server materialises
   * the snapshot into a distinct child workspace and records it on the child
   * session, so the reviewer starts there. `workingCopy` is the operator's
   * `--working-copy`, recorded on the reviewer for the manifest.
   */
  | { kind: 'branch'; parentSessionId: string; snapshotId: string; workingCopy: string };

/** The agent a reviewer session runs, as the SDK names one. */
export type ReviewerAgent = NonNullable<SpawnSessionRequest['agent']>;

/** One reviewer to launch. */
export interface ReviewerLaunch {
  /** The reviewer's name, for logs and the run's record. */
  reviewer: string;
  prompt: string;
  agent: ReviewerAgent;
  metadata?: Record<string, unknown>;
  /**
   * The session this reviewer's work is recorded under. Absent, the spawn is
   * parented to the session this process runs as (`spawn-parentage.ts`).
   */
  parent?: string;
  /** The operator-assigned launch slot (an account), resolved by the daemon. */
  launchSlot?: string;
  /** The branch an isolated workspace's checkout starts on. */
  branch?: string;
}

/** A launched reviewer, and the tree its session record says it works in. */
export interface ReviewerSession {
  reviewer: string;
  sessionId: string;
  /** Where the reviewer works, as the daemon recorded it — never as a prompt said. */
  execPath: string;
  workingCopy: string;
  provider: string;
  taskBranch: string | null;
  baseCommit: string | null;
  cleanupToken: string | null;
  /** A branched reviewer's snapshot, as ITS branch recorded it (`branch` isolation only). */
  snapshotId?: string;
  /** The AgentHarborFS branch backing a branched reviewer (`branch` isolation only). */
  branchId?: string;
}

/** How a reviewer session ended. */
export type ReviewerSessionOutcome =
  | { ok: true; status: string }
  | { ok: false; status: string; error: string; stopped: boolean };

/** Session statuses that mean an operator (or the loop) stopped the session. */
const STOPPED_STATUSES = new Set(['cancelled', 'canceled', 'stopped']);
/** Session statuses that end a session. */
const TERMINAL_STATUSES = new Set([
  'completed',
  'succeeded',
  'done',
  'finished',
  'reclaimed',
  'failed',
  'error',
  'cancelled',
  'canceled',
  'stopped',
  'timed_out',
]);

/** How often a loop polls a session record that is still being provisioned. */
const PROVISIONING_POLL_MS = 200;

function sessionLabels(session: unknown): Record<string, string> {
  const record = session as { task?: { labels?: Record<string, string> } };
  return record?.task?.labels ?? {};
}

function sessionStatus(session: unknown): string {
  const status = (session as { status?: unknown })?.status;
  return typeof status === 'string' ? status.toLowerCase() : '';
}

function labelOrNull(labels: Record<string, string>, key: string): string | null {
  const value = labels[key];
  return typeof value === 'string' && value.trim() !== '' ? value : null;
}

/**
 * Wait until the daemon has provisioned the workspace of `sessionId`, and
 * return it as the session record states it.
 *
 * The executor records the workspace on the session before it starts the
 * agent there, so a reviewer is never collected from, merged from or torn down
 * by a path a prompt named. A provisioning failure — or a session that ended
 * before it got a workspace — is an error naming why.
 */
export async function awaitProvisionedWorkspace(
  reviewer: string,
  sessionId: string,
): Promise<Omit<ReviewerSession, 'reviewer' | 'sessionId'>> {
  for (;;) {
    const session = await sdk.readSession(sessionId);
    const labels = sessionLabels(session);
    const state = labels[WORKSPACE_LABELS.state];
    if (state === 'ready') {
      const execPath = labelOrNull(labels, WORKSPACE_LABELS.path);
      if (!execPath) {
        throw new Error(`${reviewer}'s session ${sessionId} reports a workspace with no path`);
      }
      return {
        execPath,
        workingCopy: labelOrNull(labels, WORKSPACE_LABELS.workingCopy) ?? 'isolated',
        provider: labelOrNull(labels, WORKSPACE_LABELS.provider) ?? 'unknown',
        taskBranch: labelOrNull(labels, WORKSPACE_LABELS.taskBranch),
        baseCommit: labelOrNull(labels, WORKSPACE_LABELS.baseCommit),
        cleanupToken: labelOrNull(labels, WORKSPACE_LABELS.cleanupToken),
      };
    }
    if (state === 'failed') {
      throw new Error(
        `failed to prepare isolated workspace for ${reviewer}: ` +
          (labels[WORKSPACE_LABELS.error] ?? 'the daemon gave no reason'),
      );
    }
    const status = sessionStatus(session);
    if (TERMINAL_STATUSES.has(status)) {
      throw new Error(
        `${reviewer}'s session ${sessionId} ended (${status}) before its workspace was ready`,
      );
    }
    await new Promise(resolve => setTimeout(resolve, PROVISIONING_POLL_MS));
  }
}

function workspaceRequest(
  isolation: ReviewerIsolation,
  branch: string | undefined,
): SpawnSessionRequest['workspace'] {
  if (isolation.kind !== 'workspace') return undefined;
  return {
    workingCopy: isolation.workingCopy,
    ...(isolation.fsSnapshots ? { fsSnapshots: isolation.fsSnapshots } : {}),
    ...(branch ? { branch } : {}),
  };
}

/**
 * Spawn one reviewer session through the SDK and, for an isolated reviewer,
 * wait for the daemon to provision its workspace.
 *
 * `callerCheckout` is where an in-place reviewer works (the task's workspace,
 * which is where `spawnSession` puts a session that names no workspace).
 */
export async function launchReviewerSession(
  launch: ReviewerLaunch,
  isolation: ReviewerIsolation,
  callerCheckout: string,
): Promise<ReviewerSession> {
  if (isolation.kind === 'branch') return launchBranchedReviewer(launch, isolation);
  const request: SpawnSessionRequest = {
    role: 'reviewer',
    agent: launch.agent,
    prompt: launch.prompt,
    ...(launch.metadata ? { metadata: launch.metadata } : {}),
    ...(launch.launchSlot ? { launchSlot: launch.launchSlot } : {}),
  };
  const workspace = workspaceRequest(isolation, launch.branch);
  if (workspace) request.workspace = workspace;
  const origin: SpawnOrigin = launch.parent
    ? { kind: 'session', sessionId: launch.parent }
    : spawnOrigin();
  const spawned = await sdk.spawnSession(withRecordedParentage(request, origin));
  if (typeof spawned?.id !== 'string' || !spawned.id) {
    throw new Error(`spawning ${launch.reviewer}'s session returned no session id`);
  }
  if (isolation.kind === 'in-place') {
    return {
      reviewer: launch.reviewer,
      sessionId: spawned.id,
      execPath: callerCheckout,
      workingCopy: 'in-place',
      provider: 'none',
      taskBranch: null,
      baseCommit: null,
      cleanupToken: null,
    };
  }
  try {
    const provisioned = await awaitProvisionedWorkspace(launch.reviewer, spawned.id);
    return { reviewer: launch.reviewer, sessionId: spawned.id, ...provisioned };
  } catch (err) {
    // A session whose workspace never became ready is not left running
    // somewhere nobody is looking.
    await sdk.cancelSession(spawned.id).catch(() => undefined);
    throw err;
  }
}

function hasAgent(agent: ReviewerAgent | undefined): boolean {
  if (typeof agent === 'string') return agent.trim() !== '';
  return agent !== undefined && agent !== null;
}

/**
 * `launchReviewerSession` for `branch` isolation: one `sdk.branchSession` off
 * the round's snapshot, created WITH its prompt and already queued when it
 * returns (there is no second call that starts an already-branched session,
 * and there must not be — a workspace prepared in one call and entered in
 * another is the briefing shape all over again).
 *
 * Every fact the reviewer is later collected from is read from what the
 * server returned and checked rather than assumed: the child's workspace
 * (`workspaceMount`, the same string the server wrote into the child session's
 * `workspace.mount_path`), and the snapshot the child RECORDED, which must be
 * the round's — a server that resolved a different snapshot per child would
 * produce N reviews of N trees.
 *
 * `role` and `agent` are what make this a branch that ADMITS WORK rather than a
 * human forking a timeline (M35): the server checks it against the task's spend
 * ceiling under the same per-task admission lock `spawnSession` takes, so a
 * reviewer that does not fit the budget is refused (`429`) rather than quietly
 * spending outside it.
 */
async function launchBranchedReviewer(
  launch: ReviewerLaunch,
  isolation: Extract<ReviewerIsolation, { kind: 'branch' }>,
): Promise<ReviewerSession> {
  if (!hasAgent(launch.agent)) {
    // A branch that names no agent is refused by the server rather than
    // resolved to the PARENT session's (M35); refused here too, before a
    // request that can only fail is sent.
    throw new Error(
      `${launch.reviewer}'s branched session must name the agent it runs: a branch that ` +
        "names none is refused rather than inheriting its parent's",
    );
  }
  if (!launch.branch) {
    throw new Error(`${launch.reviewer}'s branched session needs a name for its fix branch`);
  }
  if (launch.launchSlot) {
    // `SessionBranchRequest` has no launch slot; dropping one silently would
    // run the reviewer on an account nobody chose.
    throw new Error(`${launch.reviewer}: a branched reviewer session cannot take a launch slot`);
  }
  const branched = (await sdk.branchSession(isolation.parentSessionId, {
    snapshotId: isolation.snapshotId,
    name: launch.branch,
    injectedMessage: launch.prompt,
    role: 'reviewer',
    agent: launch.agent,
    ...(launch.metadata ? { metadata: launch.metadata } : {}),
  })) as Record<string, unknown>;
  const execPath = branched.workspaceMount ?? branched.workspace_mount;
  if (typeof execPath !== 'string' || !execPath) {
    throw new Error('`branchSession` returned no workspaceMount');
  }
  const recordedSnapshot = branched.snapshotId ?? branched.snapshot_id;
  if (typeof recordedSnapshot !== 'string' || recordedSnapshot !== isolation.snapshotId) {
    throw new Error(
      `${launch.reviewer} was branched from ${String(recordedSnapshot)}, not from the round's ` +
        `snapshot ${isolation.snapshotId}`,
    );
  }
  const sessionId = branched.id;
  if (typeof sessionId !== 'string' || !sessionId) {
    throw new Error('`branchSession` returned no session id');
  }
  return {
    reviewer: launch.reviewer,
    sessionId,
    execPath,
    workingCopy: isolation.workingCopy,
    provider: 'agentharborfs',
    taskBranch: launch.branch,
    baseCommit: null,
    // Nothing in the LOCAL provider ledger owns a branched workspace — the
    // server materialised it and the AgentHarborFS branch record owns it.
    cleanupToken: null,
    snapshotId: recordedSnapshot,
    ...(typeof branched.branchId === 'string' ? { branchId: branched.branchId } : {}),
  };
}

/**
 * Relaunch a reviewer in the tree its previous session worked in, with a new
 * prompt — how `ah review`'s schema gate delivers a nudge.
 *
 * The continuation names its predecessor (`continuesFrom`) and asks for the
 * predecessor's workspace (`workspace.sameAs`), so the daemon starts it in the
 * very checkout whose report and commits the nudge is about; an in-place
 * reviewer simply runs in the caller's checkout again.
 */
export async function continueReviewerSession(
  previous: ReviewerSession,
  launch: ReviewerLaunch,
): Promise<ReviewerSession> {
  const request: SpawnSessionRequest = {
    role: 'reviewer',
    agent: launch.agent,
    prompt: launch.prompt,
    continuesFrom: previous.sessionId,
    ...(launch.metadata ? { metadata: launch.metadata } : {}),
    ...(launch.launchSlot ? { launchSlot: launch.launchSlot } : {}),
  };
  if (previous.workingCopy !== 'in-place') {
    request.workspace = { sameAs: previous.sessionId };
  }
  const origin: SpawnOrigin = launch.parent
    ? { kind: 'session', sessionId: launch.parent }
    : spawnOrigin();
  const spawned = await sdk.spawnSession(withRecordedParentage(request, origin));
  if (typeof spawned?.id !== 'string' || !spawned.id) {
    throw new Error(`relaunching ${previous.reviewer}'s session returned no session id`);
  }
  return { ...previous, sessionId: spawned.id };
}

/**
 * Wait for a reviewer session to end, and say how — never throwing for a
 * reviewer that failed or was stopped, because that is the reviewer's verdict
 * rather than the round's failure.
 */
export async function awaitReviewerSession(
  session: Pick<ReviewerSession, 'sessionId'>,
  timeoutMs?: number,
): Promise<ReviewerSessionOutcome> {
  try {
    await waitForSession(session.sessionId, timeoutMs);
    return { ok: true, status: 'completed' };
  } catch (err) {
    if (err instanceof SessionFailedError) {
      let status = '';
      try {
        status = sessionStatus(await sdk.readSession(session.sessionId));
      } catch {
        // The record is unreadable; the stream's account stands.
      }
      const reason = err.message.replace(/^Session \S+ failed: /, '');
      const finalStatus = status || reason;
      return {
        ok: false,
        status: finalStatus,
        error: err.message,
        stopped: STOPPED_STATUSES.has(finalStatus),
      };
    }
    throw err;
  }
}

/**
 * Run `work` over `items`, at most `limit` at a time, returning results in
 * ITEM order. Unlike `runSessionsConcurrently`, one item's failure does not
 * stop the others: every item is run and every result returned, because a
 * review round wants every reviewer's verdict, not the first failure.
 */
export async function runBounded<T, R>(
  items: readonly T[],
  limit: number,
  work: (item: T, index: number) => Promise<R>,
): Promise<R[]> {
  if (!(limit >= 1)) {
    throw new Error(`reviewer concurrency must be at least 1, got ${limit}`);
  }
  const results: R[] = new Array(items.length);
  let next = 0;
  const worker = async (): Promise<void> => {
    for (;;) {
      const index = next++;
      if (index >= items.length) return;
      results[index] = await work(items[index], index);
    }
  };
  const workers = Math.min(Math.floor(limit), Math.max(1, items.length));
  await Promise.all(Array.from({ length: workers }, () => worker()));
  return results;
}
