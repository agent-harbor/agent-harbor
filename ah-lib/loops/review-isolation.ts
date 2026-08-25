/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * How a milestone review ROUND is executed, given the working copy it runs in.
 *
 * `specs/Public/Long-Horizon-Task-Execution.md` §"Workspace Isolation for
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
 * ## Nothing here re-implements a snapshot, a branch or a merge
 *
 * Every step shells out to the command that already owns it:
 *
 * | step             | command                                             |
 * |------------------|-----------------------------------------------------|
 * | one snapshot     | `ah --json snapshot create --workspace-path …`      |
 * | one branch each  | `ah --json branch create --from-snapshot … --task-id …` |
 * | merge them all   | `ah review merge <run-dir>`                         |
 * | reclaim them     | `ah review cleanup <run-dir>`                       |
 *
 * `ah review merge` reads `parallel-reviewers.json` from the run directory and
 * merges every entry's `taskBranch` into `ah-review/<run-id>` off the single
 * recorded `baseCommit` (`crates/ah-cli/src/review.rs`
 * `merge_review_branches_from_manifest`). Writing that manifest is therefore
 * the whole of this module's merge implementation — a second `git merge` loop
 * here would be the seventh copy of a rule this campaign has spent six
 * milestones reducing to one.
 *
 * ## What this cannot do yet, named rather than faked
 *
 * The reviewer SESSION is spawned through the task-orchestration SDK
 * (`POST /api/v1/tasks/{id}/sub-sessions`), and that request has no
 * per-session workspace field: the server derives every sub-session's workspace
 * from the TASK (`crates/ah-rest-server/src/handlers/sdk.rs`, `workspace_path`
 * from `task.workspace_path`). So the loop can PREPARE a reviewer's isolated
 * workspace and tell the reviewer where it is — which is what
 * {@link reviewerWorkspaceBriefing} renders — but it cannot place the agent
 * process's cwd there the way `ah review`'s native launcher does. Closing that
 * needs a `workspacePath` on the sub-session spawn contract; until it exists,
 * the isolated mode's separation rests on the reviewer obeying its briefing,
 * and that is stated here rather than assumed anywhere.
 */

import * as fs from 'fs';
import * as path from 'path';
import { spawnSync } from 'child_process';
import { runAh } from './ask.js';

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
 * Resolve `--working-copy` (and an explicit `--review-jobs`) into a plan.
 *
 * A direct port of `resolve_review_execution` in `crates/ah-cli/src/review.rs`,
 * deliberately so: `ah review` and `ah implement`'s review round are the same
 * decision about the same repository, and two answers to "how many reviewers
 * may touch this checkout at once" is exactly one answer too many.
 *
 * - in-place, no `--review-jobs` → ONE active reviewer. Sequential is not a
 *   performance choice here; it is what makes fix-first safe, and it is also
 *   what lets each reviewer see the previous one's fixes.
 * - in-place, `--review-jobs N` → N, flagged as a shared checkout.
 * - isolated, no `--review-jobs` → all of them, because they no longer share.
 */
export function resolveReviewExecution(
  workingCopy: string,
  reviewerCount: number,
  jobs?: number,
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

  return {
    workingCopy: mode,
    concurrency: isolated ? reviewers : 1,
    isolated,
    sharedCheckout: false,
  };
}

/** One reviewer's prepared workspace. */
export interface ReviewerWorkspace {
  /** 1-based reviewer index, and the name `ah review merge` reports it under. */
  reviewer: string;
  /** Where this reviewer's copy of the tree is. */
  execPath: string;
  /** The git branch its fix commits land on. */
  taskBranch: string;
  workingCopy?: string;
  provider?: string;
  cleanupToken?: string;
  branchId?: string;
  /** Where this reviewer writes its report. */
  reportFile: string;
}

/** The single snapshot a round's reviewers were all branched from. */
export interface PreparedReviewRound {
  /** The run directory `ah review merge` / `ah review cleanup` are given. */
  runDir: string;
  /** The snapshot every workspace came from, or `null` when none was taken. */
  snapshotId: string | null;
  /** The commit all reviewer branches share, recorded in the manifest. */
  baseCommit: string;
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
 * The manifest `ah review merge` and `ah review cleanup` read.
 *
 * Field names are the ones `write_parallel_manifest` emits in
 * `crates/ah-cli/src/review.rs`; this is a cross-language contract, so it is
 * written from the shape that side parses rather than from a shape invented
 * here.
 */
export function writeReviewManifest(round: PreparedReviewRound): string {
  const manifest = round.workspaces.map(workspace => ({
    reviewer: workspace.reviewer,
    workspace: workspace.execPath,
    cleanupToken: workspace.cleanupToken ?? null,
    workingCopy: workspace.workingCopy ?? null,
    provider: workspace.provider ?? null,
    taskBranch: workspace.taskBranch,
    baseCommit: round.baseCommit,
    reportFile: workspace.reportFile,
  }));
  fs.mkdirSync(round.runDir, { recursive: true });
  const manifestPath = path.join(round.runDir, 'parallel-reviewers.json');
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  return manifestPath;
}

export interface PrepareReviewRoundOptions {
  /** The campaign's working copy — the tree the reviewers branch FROM. */
  workspace: string;
  /** Where the manifest, prompts and reports for this round live. */
  runDir: string;
  /** `--working-copy`, already resolved. */
  workingCopy: string;
  /** A human-readable label for the snapshot (`pre-review-M3-i1-r1`). */
  label: string;
  /** Where each reviewer writes its report, in reviewer order. */
  reportFiles: string[];
}

/**
 * Take ONE snapshot, then prepare one reviewer workspace per reviewer from it.
 *
 * The snapshot is taken BEFORE any reviewer starts and is taken exactly once,
 * which is the property that makes the round comparable: N reviewers reviewing
 * N different trees are not N reviews of one milestone. `ah branch create
 * --from-snapshot` is what turns that one snapshot into N workspaces.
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
  const { workspace, runDir, workingCopy, label, reportFiles } = options;

  let baseCommit: string;
  try {
    baseCommit = git(workspace, ['rev-parse', 'HEAD']);
  } catch (err) {
    console.warn(
      `  !! isolated review needs a git base commit in ${workspace}: ${(err as Error).message}`,
    );
    return null;
  }

  // ONE snapshot for the whole round. A provider that cannot give us one is
  // not a failure — `Long-Horizon-Task-Execution.md` says to "call the normal
  // workspace preparation path once per reviewer" in that case — so the
  // snapshot id stays null and each `branch create` below snapshots for itself.
  let snapshotId: string | null = null;
  try {
    const created = parseJson(
      'ah snapshot create',
      await runAh(['--json', 'snapshot', 'create', '--workspace-path', workspace, '--name', label]),
    );
    const id = created.id ?? created.snapshotId ?? created.snapshot_id;
    snapshotId = typeof id === 'string' && id ? id : null;
    if (!snapshotId) {
      console.warn('  !! `ah snapshot create` returned no snapshot id; branching per reviewer');
    }
  } catch (err) {
    console.warn(
      `  !! no shared base snapshot (${(err as Error).message}); branching per reviewer instead`,
    );
  }

  const workspaces: ReviewerWorkspace[] = [];
  for (const [index, reportFile] of reportFiles.entries()) {
    const reviewer = `reviewer-${index + 1}`;
    const taskBranch = `${label}-${reviewer}`;
    try {
      const created = parseJson(
        'ah branch create',
        await runAh([
          '--json',
          'branch',
          'create',
          '--cwd',
          workspace,
          '--working-copy',
          workingCopy,
          '--task-id',
          taskBranch,
          ...(snapshotId ? ['--from-snapshot', snapshotId] : []),
        ]),
      );
      const execPath = created.exec_path ?? created.execPath;
      if (typeof execPath !== 'string' || !execPath) {
        throw new Error('`ah branch create` returned no exec_path');
      }
      workspaces.push({
        reviewer,
        execPath,
        // `--task-id` is what asks for the branch, so the branch the command
        // reports is authoritative; falling back to the requested name keeps a
        // provider that does not echo it from silently dropping out of the
        // merge manifest.
        taskBranch: (created.task_branch as string) ?? (created.taskBranch as string) ?? taskBranch,
        ...(typeof created.working_copy === 'string' ? { workingCopy: created.working_copy } : {}),
        ...(typeof created.provider === 'string' ? { provider: created.provider } : {}),
        ...(typeof created.cleanup_token === 'string'
          ? { cleanupToken: created.cleanup_token }
          : {}),
        ...(typeof created.branch_id === 'string' ? { branchId: created.branch_id } : {}),
        reportFile,
      });
    } catch (err) {
      console.warn(`  !! could not prepare ${reviewer}'s workspace: ${(err as Error).message}`);
      // A round with SOME reviewers isolated and others sharing the campaign
      // checkout is the worst of both: the sharing ones still race, and nothing
      // in the report says which were which. Reclaim what was prepared and let
      // the caller run the whole round sequentially in place.
      await cleanupReviewRound({ runDir, snapshotId, baseCommit, workspaces });
      return null;
    }
  }

  const round: PreparedReviewRound = { runDir, snapshotId, baseCommit, workspaces };
  writeReviewManifest(round);
  return round;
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
 * Mirrors `coordinator_branch_for_run` in `crates/ah-cli/src/review.rs`: the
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

/** Reclaim the round's prepared workspaces, through `ah review cleanup`. */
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
}

/**
 * The paragraph that tells a reviewer which tree is its own.
 *
 * Rendered into the reviewer's prompt for the isolated mode only. In-place
 * reviewers get nothing extra, because the harness's "your isolated workspace"
 * is then the campaign's checkout and a second, contradictory statement of
 * where to work is precisely the duplication this milestone is removing.
 *
 * See the module header for why this is a briefing rather than a cwd.
 */
export function reviewerWorkspaceBriefing(workspace: ReviewerWorkspace): string {
  return [
    '## Your workspace',
    '',
    `Your isolated workspace for this review is \`${workspace.execPath}\`, checked out on the`,
    `branch \`${workspace.taskBranch}\`. Every other reviewer in this round has their own`,
    'workspace branched from the same snapshot, so your fixes cannot collide with theirs and',
    'you must not edit any tree but this one.',
    '',
    `Work there: read, edit, test and \`git commit\` inside \`${workspace.execPath}\`. The`,
    'supervisor merges every reviewer branch afterwards, and a `fixes_applied` entry with no',
    'commit on your branch is lost work, not a fix.',
  ].join('\n');
}
