/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Collecting reviewers' commits into the caller's repository — the step whose
 * absence destroyed a real security fix
 * (issue `2026-09-28-ah-review-never-collects-reviewer-branches-from-isolated-workspaces`, closed in `cbbdd10930`).
 *
 * `collectBranches` (`ah-lib/loops/review-isolation.ts`) is the only
 * implementation since M2 of
 * `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
 * deleted the Rust one, and both review loops — `ah review`'s and
 * `ah implement`'s review round — use it. These cells are the ones that pinned
 * the Rust step (`crates/ah-cli/tests/review_branch_collection.rs`), moved here
 * with it, on the same fixture: a caller repository and reviewer workspaces
 * cloned from it with `--no-hardlinks`, so each has its OWN object store, as a
 * cow-overlay workspace has. The defect is a property of the object store, not
 * of ZFS; this reproduces exactly that distinction without a snapshot provider.
 *
 * Everything here is real git.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { collectBranches, collectionFailureDetail } from '../loops/review-isolation.js';

let root: string;
let caller: string;

function git(cwd: string, args: string[]): string {
  const result = spawnSync('git', ['-C', cwd, ...args], { encoding: 'utf8' });
  if (result.status !== 0)
    throw new Error(`git ${args.join(' ')} in ${cwd} failed: ${result.stderr}`);
  return (result.stdout ?? '').trim();
}

function resolves(repo: string, rev: string): boolean {
  return (
    spawnSync('git', ['-C', repo, 'rev-parse', '--verify', '--quiet', `${rev}^{commit}`]).status ===
    0
  );
}

/** A reviewer workspace with its OWN object store, on its task branch. */
function reviewerWorkspace(name: string, branch: string): string {
  const workspace = path.join(root, name);
  const clone = spawnSync('git', ['clone', '--no-hardlinks', '-q', caller, workspace]);
  if (clone.status !== 0) throw new Error(`cloning ${name} failed`);
  git(workspace, ['config', 'user.email', 'reviewer@test.invalid']);
  git(workspace, ['config', 'user.name', 'Reviewer']);
  git(workspace, ['config', 'commit.gpgsign', 'false']);
  git(workspace, ['checkout', '-q', '-b', branch]);
  return workspace;
}

function commitFix(workspace: string, message: string): string {
  const file = path.join(workspace, 'fix.txt');
  const existing = fs.existsSync(file) ? fs.readFileSync(file, 'utf8') : '';
  fs.writeFileSync(file, `${existing}${message}\n`);
  git(workspace, ['add', '.']);
  git(workspace, ['commit', '-qm', message]);
  return git(workspace, ['rev-parse', 'HEAD']);
}

beforeEach(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'review-collection-'));
  caller = path.join(root, 'caller');
  fs.mkdirSync(caller, { recursive: true });
  git(caller, ['init', '-q', '-b', 'main']);
  git(caller, ['config', 'user.email', 'caller@test.invalid']);
  git(caller, ['config', 'user.name', 'Caller']);
  git(caller, ['config', 'commit.gpgsign', 'false']);
  fs.writeFileSync(path.join(caller, 'README'), 'caller\n');
  git(caller, ['add', '.']);
  git(caller, ['commit', '-qm', 'base']);
});

afterEach(() => {
  fs.rmSync(root, { recursive: true, force: true });
});

describe('collectBranches', () => {
  it("brings a reviewer's committed fix into the caller's repository as its branch", () => {
    // was: a_committed_fix_reaches_the_callers_repository_and_teardown_waits_for_it
    const branch = 'ah-review-security-secrets-f5082bd8';
    const workspace = reviewerWorkspace('security-secrets', branch);
    const fix = commitFix(workspace, 'fix the secret leak');
    expect(resolves(caller, branch), 'the branch starts absent from the caller').toBe(false);
    expect(resolves(caller, fix), "the commit starts absent from the caller's store").toBe(false);

    const report = collectBranches(caller, [
      { reviewer: 'security-secrets', execPath: workspace, taskBranch: branch },
    ]);

    expect(report.failures).toEqual([]);
    expect(report.collected).toEqual(['security-secrets']);
    expect(git(caller, ['rev-parse', branch])).toBe(fix);
    expect(git(caller, ['log', '-1', '--format=%s', branch])).toContain('fix the secret leak');
  });

  it('collects a reviewer that committed nothing, as a branch that merges as a no-op', () => {
    // was: a_reviewer_that_committed_nothing_still_merges_as_a_no_op
    const base = git(caller, ['rev-parse', 'HEAD']);
    const quietBranch = 'ah-review-idioms-0000aaaa';
    const quiet = reviewerWorkspace('idioms', quietBranch);
    const lostBranch = 'ah-review-security-injection-7a7d9073';

    const report = collectBranches(caller, [
      { reviewer: 'idioms', execPath: quiet, taskBranch: quietBranch },
      // A workspace that is already gone: what a destroyed clone looks like.
      {
        reviewer: 'security-injection',
        execPath: path.join(root, 'destroyed-clone'),
        taskBranch: lostBranch,
      },
    ]);

    expect(report.collected).toEqual(['idioms']);
    expect(git(caller, ['rev-parse', quietBranch]), 'it fetches its own base commit').toBe(base);
    git(caller, ['merge', '--no-ff', '-m', 'review: merge idioms', quietBranch]);
    expect(git(caller, ['rev-parse', 'HEAD']), 'merging it changes nothing').toBe(base);

    // The failed fetch is a different observation, not an absent one.
    expect(report.failures.map(failure => failure.reviewer)).toEqual(['security-injection']);
    expect(resolves(caller, lostBranch), 'a failure leaves no branch that looks collected').toBe(
      false,
    );
    const detail = collectionFailureDetail(report)!;
    expect(detail).toContain('security-injection');
    expect(detail).toContain('destroyed-clone');
  });

  it("keeps collecting after one reviewer's collection fails", () => {
    // was: one_failed_collection_keeps_the_others_and_reaches_the_runs_outcome
    const goodBranch = 'ah-review-security-secrets-f5082bd8';
    const good = reviewerWorkspace('security-secrets', goodBranch);
    const fix = commitFix(good, 'fix the secret leak');

    // The failing reviewer is listed FIRST, so collection that aborted on the
    // first failure would lose the second reviewer's fix.
    const report = collectBranches(caller, [
      {
        reviewer: 'security-injection',
        execPath: path.join(root, 'destroyed-clone'),
        taskBranch: 'ah-review-security-injection-7a7d9073',
      },
      { reviewer: 'security-secrets', execPath: good, taskBranch: goodBranch },
    ]);

    expect(report.collected).toEqual(['security-secrets']);
    expect(git(caller, ['rev-parse', goodBranch])).toBe(fix);
    expect(report.failures).toHaveLength(1);
  });

  it('collects a fix committed on a detached HEAD, which the task branch does not hold', () => {
    const branch = 'ah-review-security-detached';
    const workspace = reviewerWorkspace('security', branch);
    git(workspace, ['checkout', '-q', '--detach']);
    const fix = commitFix(workspace, 'fix on a detached head');
    expect(git(workspace, ['rev-parse', branch]), 'the premise: the branch stayed behind').not.toBe(
      fix,
    );

    collectBranches(caller, [{ reviewer: 'security', execPath: workspace, taskBranch: branch }]);

    expect(git(caller, ['rev-parse', branch])).toBe(fix);
  });

  it('collects a worktree reviewer without fetching, and an in-place reviewer as itself', () => {
    const branch = 'ah-review-architecture-wt';
    const worktree = path.join(root, 'worktree');
    git(caller, ['worktree', 'add', '-q', '-b', branch, worktree]);
    git(worktree, ['config', 'user.email', 'reviewer@test.invalid']);
    git(worktree, ['config', 'user.name', 'Reviewer']);
    const fix = commitFix(worktree, 'worktree fix');

    const report = collectBranches(caller, [
      { reviewer: 'architecture', execPath: worktree, taskBranch: branch },
      // In place: the reviewer worked in the caller's own checkout, and a
      // fetch from oneself into a checked-out branch would be refused.
      { reviewer: 'idioms', execPath: caller, taskBranch: 'main' },
      // No branch of its own (a remote sandbox): nothing to collect.
      { reviewer: 'remote', execPath: path.join(root, 'nowhere'), taskBranch: null },
    ]);

    expect(report.failures).toEqual([]);
    expect(report.collected).toEqual(['architecture', 'idioms']);
    expect(git(caller, ['rev-parse', branch])).toBe(fix);
  });
});
