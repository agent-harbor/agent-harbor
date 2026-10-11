/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah review`'s report gates and nudges (`ah-lib/loops/review-gates.ts`).
 *
 * These cells are the Rust unit tests that pinned the gates in
 * `crates/ah-cli/src/review/machinery.rs`, moved here with them on the same
 * fixtures; each names the Rust test it replaces. Everything git here is real
 * git — including file-backed submodules, because the submodule branch of the
 * hallucination guard is exactly the part a fake would get wrong.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  REVIEWER_NUDGE_BUDGET,
  REVIEWER_NUDGE_CONTEXT_MAX_BYTES,
  acceptReviewerReport,
  applyCollectedRemotePatchIfNeeded,
  backupExistingReviewerArtifact,
  checkReviewerReport,
  formatReviewerNudge,
  formatReviewerNudgeAttemptContext,
  isPassingReport,
  missingClaimedFixPaths,
  prepareReviewerNudge,
  readReviewReport,
  readSubmoduleSha,
  readTextArtifactExcerpt,
  reviewerNudgeBackupPath,
  validateReviewReport,
  validateWorkspaceChangedPathsForFixes,
  validateWorkspaceHasCommitForFixes,
  workspaceHasCommitsSince,
  type GatePlan,
  type ReviewReport,
} from '../loops/review-gates.js';

let temp: string;

beforeEach(() => {
  temp = fs.mkdtempSync(path.join(os.tmpdir(), 'review-gates-'));
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(temp, { recursive: true, force: true });
});

// ---------------------------------------------------------------------------
// Fixtures (ports of the Rust test helpers)
// ---------------------------------------------------------------------------

/** `run_git_sync`: run git in `dir`, failing loudly with its output. */
function git(dir: string, args: string[]): string {
  const result = spawnSync('git', args, { cwd: dir, encoding: 'utf8' });
  if (result.status !== 0) {
    throw new Error(
      `git ${args.join(' ')} in ${dir} failed\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    );
  }
  return (result.stdout ?? '').trim();
}

/** Identity and no signing, so a host's git config cannot break a commit. */
function configureIdentity(repo: string, email: string, name: string): void {
  git(repo, ['config', 'user.email', email]);
  git(repo, ['config', 'user.name', name]);
  git(repo, ['config', 'commit.gpgsign', 'false']);
}

/** `init_one_commit_repo`: one commit of `tracked.txt`; returns HEAD. */
function initOneCommitRepo(repo: string): string {
  fs.mkdirSync(repo, { recursive: true });
  git(repo, ['init', '-q', '-b', 'main']);
  configureIdentity(repo, 'fix-without-commit@example.invalid', 'Fix Without Commit');
  fs.writeFileSync(path.join(repo, 'tracked.txt'), 'base\n');
  git(repo, ['add', 'tracked.txt']);
  git(repo, ['commit', '-qm', 'initial']);
  return git(repo, ['rev-parse', 'HEAD']);
}

/** `init_repo_with_real_fix`: base commit, then a reviewer commit to `src/foo.rs`. */
function initRepoWithRealFix(repo: string): string {
  fs.mkdirSync(path.join(repo, 'src'), { recursive: true });
  git(repo, ['init', '-q', '-b', 'main']);
  configureIdentity(repo, 'hallucination-guard@example.invalid', 'Hallucination Guard');
  fs.writeFileSync(path.join(repo, 'src', 'foo.rs'), '// base\n');
  fs.writeFileSync(path.join(repo, 'README.md'), 'base\n');
  git(repo, ['add', 'src/foo.rs', 'README.md']);
  git(repo, ['commit', '-qm', 'initial']);
  const base = git(repo, ['rev-parse', 'HEAD']);
  fs.writeFileSync(path.join(repo, 'src', 'foo.rs'), '// reviewer edit\n');
  git(repo, ['add', 'src/foo.rs']);
  git(repo, ['commit', '-qm', 'review(security-lifecycle): tighten foo']);
  return base;
}

/**
 * `init_repo_with_named_submodule`: a parent repo whose `submoduleDir` is a
 * file-backed submodule. Returns the parent and its base commit (with the
 * submodule added).
 */
function initRepoWithNamedSubmodule(
  workdir: string,
  submoduleDir: string,
): { parent: string; base: string } {
  const subSource = path.join(workdir, 'sub-source');
  fs.mkdirSync(path.join(subSource, 'src'), { recursive: true });
  git(subSource, ['init', '-q', '-b', 'main']);
  configureIdentity(subSource, 'sub@example.invalid', 'Sub');
  fs.writeFileSync(path.join(subSource, 'src', 'bar.rs'), '// base bar\n');
  git(subSource, ['add', 'src/bar.rs']);
  git(subSource, ['commit', '-qm', 'sub initial']);

  const parent = path.join(workdir, 'parent');
  fs.mkdirSync(parent, { recursive: true });
  git(parent, ['init', '-q', '-b', 'main']);
  configureIdentity(parent, 'parent@example.invalid', 'Parent');
  git(parent, ['config', 'protocol.file.allow', 'always']);
  fs.writeFileSync(path.join(parent, 'README.md'), 'parent base\n');
  git(parent, ['add', 'README.md']);
  git(parent, ['commit', '-qm', 'parent initial']);

  // Fails loudly if file-backed submodules cannot be created here: these cells
  // must exercise the guard rather than silently skip the submodule case.
  git(parent, [
    '-c',
    'protocol.file.allow=always',
    'submodule',
    'add',
    '-q',
    '--',
    subSource,
    submoduleDir,
  ]);
  configureIdentity(path.join(parent, submoduleDir), 'sub@example.invalid', 'Sub');
  git(parent, ['commit', '-qm', 'parent: add sub submodule']);
  return { parent, base: git(parent, ['rev-parse', 'HEAD']) };
}

/** `commit_platform_device_handler_fix`: a nested commit inside the submodule plus the pointer bump. */
function commitPlatformDeviceHandlerFix(parent: string, sub: string): string {
  const subRoot = path.join(parent, sub);
  const relative = 'crates/ah-vault-sync/src/device_handlers.rs';
  fs.mkdirSync(path.join(subRoot, path.dirname(relative)), { recursive: true });
  fs.writeFileSync(path.join(subRoot, relative), '// reviewed device handler\n');
  git(subRoot, ['add', relative]);
  git(subRoot, ['commit', '-qm', 'review(security-access-control): harden device handlers']);
  git(parent, ['add', sub]);
  git(parent, ['commit', '-qm', 'review(security-access-control): bump platform pointer']);
  return relative;
}

/** A remote reviewer workspace cloned from `workspace` with its own object store. */
function cloneRemoteWorkspace(workspace: string): string {
  const remote = path.join(temp, 'remote-workspace');
  git(temp, ['clone', '-q', '--no-hardlinks', workspace, remote]);
  configureIdentity(remote, 'remote-reviewer@example.invalid', 'Remote Reviewer');
  return remote;
}

/** Commit `content` to `tracked.txt` in the remote and collect it as a format-patch bundle. */
function collectRemotePatch(remote: string, base: string, content: string): string {
  fs.writeFileSync(path.join(remote, 'tracked.txt'), content);
  git(remote, ['add', 'tracked.txt']);
  git(remote, ['commit', '-qm', 'review(security-auth): apply remote fix']);
  const patchFile = path.join(temp, 'security-auth.patch');
  const patch = spawnSync('git', ['-C', remote, 'format-patch', '--stdout', `${base}..HEAD`]);
  if (patch.status !== 0) throw new Error(`format-patch failed: ${patch.stderr}`);
  fs.writeFileSync(patchFile, patch.stdout);
  return patchFile;
}

function report(overrides: Partial<ReviewReport> = {}): ReviewReport {
  return {
    summary: 'fixed',
    fixes_applied: [],
    blocking_issues: [],
    warnings: [],
    verdict: 'pass',
    ...overrides,
  };
}

/** `make_report_with_paths`. */
function reportWithPaths(paths: string[]): ReviewReport {
  return report({
    fixes_applied: paths.map(p => ({
      path: p,
      description: 'Targeted fix',
      verification: 'Added regression test and ran `cargo test`.',
    })),
  });
}

function remoteFixReport(): ReviewReport {
  return report({
    summary: 'fixed remotely',
    fixes_applied: [
      {
        path: 'tracked.txt',
        description: 'Applied a remote reviewer fix',
        verification: 'Automated regression test',
      },
    ],
  });
}

/** The message a gate threw. */
function thrown(body: () => unknown): string {
  try {
    body();
  } catch (error) {
    return error instanceof Error ? error.message : String(error);
  }
  throw new Error('expected the gate to throw');
}

// ---------------------------------------------------------------------------
// Report schema and verdicts
// ---------------------------------------------------------------------------

describe('report schema and verdicts', () => {
  it('passing requires a pass verdict and no blockers', () => {
    // Replaces Rust `passing_report_requires_pass_verdict_and_no_blockers`.
    const passing = report({ summary: 'ok' });
    expect(isPassingReport(passing)).toBe(true);
    expect(isPassingReport({ ...passing, blocking_issues: [{ description: 'bug' }] })).toBe(false);
    expect(isPassingReport({ ...passing, verdict: 'PASS' })).toBe(true);
    expect(isPassingReport({ ...passing, verdict: null })).toBe(false);
  });

  it('security reports reject manual fix verification', () => {
    // Replaces Rust `security_report_rejects_manual_fix_verification`.
    const weak = report({
      fixes_applied: [
        {
          path: 'src/auth.rs',
          description: 'Tightened auth check',
          verification: 'Manual inspection of the modified file',
        },
      ],
    });
    expect(thrown(() => validateReviewReport('security-auth', weak))).toBe(
      'security fix #0 for src/auth.rs does not cite automated verification; ' +
        'security fixes must be proven by a regression test or concrete test command, ' +
        'not manual inspection',
    );
  });

  it('security reports accept automated fix verification', () => {
    // Replaces Rust `security_report_accepts_automated_fix_verification`.
    const strong = report({
      fixes_applied: [
        {
          path: 'src/auth.rs',
          description: 'Tightened auth check',
          verification:
            'Added regression test rejects_cross_tenant_access and ran `cargo test rejects_cross_tenant_access`; it passes',
        },
      ],
    });
    expect(() => validateReviewReport('security-access-control', strong)).not.toThrow();
  });

  it('non-security reports keep the existing pass verdict behaviour', () => {
    // Replaces Rust `non_security_report_keeps_existing_pass_verdict_behavior`.
    const manual = report({
      fixes_applied: [
        {
          path: 'src/style.rs',
          description: 'Updated formatting',
          verification: 'Manual inspection',
        },
      ],
    });
    expect(() => validateReviewReport('idioms', manual)).not.toThrow();
  });

  it('reads reports with serde defaults and the Rust error prefixes', () => {
    // No single Rust counterpart: pins `read_review_report`'s defaults and the
    // context each failure carries.
    const file = path.join(temp, 'report.json');
    fs.writeFileSync(file, '{"verdict":"pass","extra":1}');
    expect(readReviewReport(file)).toEqual({
      summary: null,
      fixes_applied: [],
      blocking_issues: [],
      warnings: [],
      verdict: 'pass',
    });

    const missing = path.join(temp, 'missing.json');
    expect(thrown(() => readReviewReport(missing))).toBe(
      `failed to read review report ${missing}: No such file or directory (os error 2)`,
    );

    fs.writeFileSync(file, 'not json');
    expect(thrown(() => readReviewReport(file))).toMatch(
      new RegExp(`^failed to parse review report ${file.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}: `),
    );

    fs.writeFileSync(file, '{"blocking_issues":null}');
    expect(thrown(() => readReviewReport(file))).toBe(
      `failed to parse review report ${file}: invalid type: null, expected a sequence`,
    );
    fs.writeFileSync(file, '{"verdict":5}');
    expect(thrown(() => readReviewReport(file))).toBe(
      `failed to parse review report ${file}: invalid type: integer \`5\`, expected a string`,
    );
  });
});

// ---------------------------------------------------------------------------
// Fix-without-commit guard
// ---------------------------------------------------------------------------

describe('fix-without-commit guard', () => {
  it('rejects uncommitted fixes', () => {
    // Replaces Rust `fix_without_commit_guard_rejects_uncommitted_fixes`.
    const repo = path.join(temp, 'repo');
    const base = initOneCommitRepo(repo);
    fs.writeFileSync(path.join(repo, 'tracked.txt'), 'reviewer-edit\n');
    const uncommitted = report({
      fixes_applied: [
        {
          path: 'tracked.txt',
          description: 'Tightened the guard',
          verification: 'Added regression test guard_blocks_attack and ran `cargo test`.',
        },
      ],
    });

    const message = thrown(() =>
      validateWorkspaceHasCommitForFixes('security-auth', repo, base, uncommitted),
    );
    expect(message).toContain('no commits beyond base');
    expect(message).toContain('security-auth');
    expect(message).toContain(base);
    expect(message).toBe(
      `security-auth reviewer reported 1 fix(es) in fixes_applied but the workspace at ${repo} has no commits beyond base ${base}. ` +
        'The reviewer must `git add` + `git commit -m "review(security-auth): <summary>"` BEFORE writing the JSON report so the supervisor can merge the fix.',
    );
  });

  it('accepts committed fixes', () => {
    // Replaces Rust `fix_without_commit_guard_accepts_committed_fixes`.
    const repo = path.join(temp, 'repo');
    const base = initOneCommitRepo(repo);
    fs.writeFileSync(path.join(repo, 'tracked.txt'), 'reviewer-edit\n');
    git(repo, ['add', 'tracked.txt']);
    git(repo, ['commit', '-qm', 'review(security-auth): tighten the guard']);

    expect(() =>
      validateWorkspaceHasCommitForFixes(
        'security-auth',
        repo,
        base,
        report({
          fixes_applied: [
            {
              path: 'tracked.txt',
              description: 'Tightened the guard',
              verification: 'Automated regression test',
            },
          ],
        }),
      ),
    ).not.toThrow();
  });

  it('allows a clean pass with no fixes', () => {
    // Replaces Rust `fix_without_commit_guard_allows_clean_pass_with_no_fixes`.
    const repo = path.join(temp, 'repo');
    const base = initOneCommitRepo(repo);
    expect(() =>
      validateWorkspaceHasCommitForFixes('idioms', repo, base, report({ summary: 'nothing' })),
    ).not.toThrow();
  });

  it('is skipped when no base was recorded', () => {
    // Replaces Rust `fix_without_commit_guard_is_skipped_when_no_base_recorded`.
    const repo = path.join(temp, 'repo');
    initOneCommitRepo(repo);
    expect(() =>
      validateWorkspaceHasCommitForFixes('idioms', repo, null, reportWithPaths(['tracked.txt'])),
    ).not.toThrow();
  });

  it('wraps an undiffable base in the reviewer context', () => {
    // No single Rust counterpart: pins the `{err:#}` chain of the guard.
    const repo = path.join(temp, 'repo');
    initOneCommitRepo(repo);
    const message = thrown(() =>
      validateWorkspaceHasCommitForFixes('idioms', repo, 'deadbeef', reportWithPaths(['x'])),
    );
    expect(message.startsWith(`idioms reviewer could not prove committed fixes in ${repo}: `)).toBe(
      true,
    );
    expect(message).toContain(
      `reviewer workspace at ${repo} could not be diffed against base deadbeef: `,
    );
  });
});

// ---------------------------------------------------------------------------
// Remote patch handoff
// ---------------------------------------------------------------------------

describe('remote patch handoff', () => {
  it('applies the collected patch before the commit guard', () => {
    // Replaces Rust `remote_patch_handoff_applies_collected_patch_before_commit_guard`.
    const workspace = path.join(temp, 'workspace');
    const base = initOneCommitRepo(workspace);
    const remote = cloneRemoteWorkspace(workspace);
    const patchFile = collectRemotePatch(remote, base, 'remote reviewer fix\n');
    const fixReport = remoteFixReport();

    expect(workspaceHasCommitsSince(workspace, base)).toBe(false);
    applyCollectedRemotePatchIfNeeded('security-auth', workspace, base, patchFile, fixReport);

    expect(workspaceHasCommitsSince(workspace, base)).toBe(true);
    expect(fs.readFileSync(path.join(workspace, 'tracked.txt'), 'utf8')).toBe(
      'remote reviewer fix\n',
    );
    expect(() =>
      validateWorkspaceHasCommitForFixes('security-auth', workspace, base, fixReport),
    ).not.toThrow();
    expect(() =>
      validateWorkspaceChangedPathsForFixes('security-auth', workspace, base, fixReport),
    ).not.toThrow();
  });

  it('applies when the host has an unrelated commit since base', () => {
    // Replaces Rust `remote_patch_handoff_applies_when_host_has_unrelated_commit_since_base`.
    const workspace = path.join(temp, 'workspace');
    const base = initOneCommitRepo(workspace);
    const remote = cloneRemoteWorkspace(workspace);
    fs.writeFileSync(path.join(workspace, 'host-only.txt'), 'host coordinator work\n');
    git(workspace, ['add', 'host-only.txt']);
    git(workspace, ['commit', '-qm', 'fix(rest): unrelated host work']);
    const patchFile = collectRemotePatch(remote, base, 'remote reviewer fix\n');
    const fixReport = remoteFixReport();

    expect(workspaceHasCommitsSince(workspace, base)).toBe(true);
    // The unrelated host commit must not be mistaken for the remote fix.
    expect(missingClaimedFixPaths(workspace, base, fixReport)).toEqual(['tracked.txt']);

    applyCollectedRemotePatchIfNeeded('security-auth', workspace, base, patchFile, fixReport);
    expect(fs.readFileSync(path.join(workspace, 'tracked.txt'), 'utf8')).toBe(
      'remote reviewer fix\n',
    );
    expect(() =>
      validateWorkspaceChangedPathsForFixes('security-auth', workspace, base, fixReport),
    ).not.toThrow();
  });

  it('the gate does not apply the patch or nudge for a dirty host checkout', () => {
    // Replaces Rust `remote_patch_handoff_gate_does_not_apply_patch_or_nudge_for_dirty_host_checkout`.
    const workspace = path.join(temp, 'workspace');
    const base = initOneCommitRepo(workspace);
    // Inherited dirty state on the host, as a dirty VM/devcontainer starting
    // point has: `git am` into it is a coordinator concern, not something a
    // schema nudge to the finished remote reviewer can repair.
    fs.writeFileSync(path.join(workspace, 'tracked.txt'), 'host inherited dirty state\n');
    const remote = cloneRemoteWorkspace(workspace);
    const patchFile = collectRemotePatch(
      remote,
      base,
      'host inherited dirty state\nremote reviewer fix\n',
    );

    const outputFile = path.join(temp, 'report.json');
    fs.writeFileSync(outputFile, JSON.stringify(remoteFixReport(), null, 2));
    const promptFile = path.join(temp, 'prompt.md');
    fs.writeFileSync(promptFile, 'review prompt');
    const plan: GatePlan = {
      reviewer: 'security-auth',
      outputFile,
      promptFile,
      execPath: workspace,
      baseCommit: base,
      remotePatchFile: patchFile,
    };

    const checked = checkReviewerReport(plan);
    expect(checked.valid).toBe(true);
    if (!checked.valid) return;
    expect(checked.report.verdict).toBe('pass');
    expect(workspaceHasCommitsSince(workspace, base)).toBe(false);

    const message = thrown(() =>
      applyCollectedRemotePatchIfNeeded(
        'security-auth',
        workspace,
        base,
        patchFile,
        checked.report,
      ),
    );
    expect(message.includes('applying it to') || message.includes('local changes')).toBe(true);
  });

  it('rejects a missing patch when the host has no remote commit', () => {
    // Replaces Rust `remote_patch_handoff_rejects_missing_patch_when_host_has_no_remote_commit`.
    const workspace = path.join(temp, 'workspace');
    const base = initOneCommitRepo(workspace);
    const missingPatch = path.join(temp, 'missing.patch');

    const message = thrown(() =>
      applyCollectedRemotePatchIfNeeded(
        'security-auth',
        workspace,
        base,
        missingPatch,
        remoteFixReport(),
      ),
    );
    expect(message).toContain('collected patch handoff file');
    expect(message).toContain(missingPatch);
    expect(message).toBe(
      `security-auth reviewer reported fixes from a remote VM/devcontainer, but the collected patch handoff file ${missingPatch} was not found: No such file or directory (os error 2)`,
    );
  });

  it('rejects an empty patch handoff in the gate', () => {
    // No single Rust counterpart: the empty-file arm of
    // `validate_remote_patch_handoff_for_fixes`, through `check_reviewer_report`.
    const workspace = path.join(temp, 'workspace');
    const base = initOneCommitRepo(workspace);
    const patchFile = path.join(temp, 'empty.patch');
    fs.writeFileSync(patchFile, '');
    const outputFile = path.join(temp, 'report.json');
    fs.writeFileSync(outputFile, JSON.stringify(remoteFixReport()));

    const checked = checkReviewerReport({
      reviewer: 'security-auth',
      outputFile,
      promptFile: path.join(temp, 'p.md'),
      execPath: workspace,
      baseCommit: base,
      remotePatchFile: patchFile,
    });
    expect(checked).toEqual({
      valid: false,
      error:
        `security-auth reviewer reported fixes from a remote VM/devcontainer, but the collected patch handoff file ${patchFile} is empty. ` +
        `The reviewer must run \`git format-patch --stdout ${base}..HEAD > ${patchFile}\` in the remote workspace before writing the JSON report.`,
    });
  });
});

// ---------------------------------------------------------------------------
// Hallucination guard
// ---------------------------------------------------------------------------

describe('hallucination guard', () => {
  it('rejects paths not in the diff', () => {
    // Replaces Rust `hallucination_guard_rejects_paths_not_in_diff`.
    const repo = path.join(temp, 'repo');
    const base = initRepoWithRealFix(repo);
    const message = thrown(() =>
      validateWorkspaceChangedPathsForFixes(
        'security-lifecycle',
        repo,
        base,
        reportWithPaths(['src/foo.rs', 'src/missing.rs']),
      ),
    );
    expect(message).toContain('src/missing.rs');
    expect(message).not.toContain('src/foo.rs');
    expect(message).toContain('security-lifecycle');
    expect(message).toContain("not present in the workspace's actual git diff");
    expect(message).toBe(
      `security-lifecycle reviewer report lists 1 fix path(s) that are not present in the workspace's actual git diff against base ${base} at ${repo}: [src/missing.rs]. ` +
        'Either make the edit in this turn and commit it, or remove the bogus entries from fixes_applied.',
    );
  });

  it('accepts paths present in the diff', () => {
    // Replaces Rust `hallucination_guard_accepts_paths_present_in_diff`.
    const repo = path.join(temp, 'repo');
    const base = initRepoWithRealFix(repo);
    expect(() =>
      validateWorkspaceChangedPathsForFixes(
        'security-lifecycle',
        repo,
        base,
        reportWithPaths(['src/foo.rs']),
      ),
    ).not.toThrow();
  });

  it('normalizes a leading ./ in a claimed path', () => {
    // Replaces Rust `hallucination_guard_normalizes_leading_dot_slash_in_claimed_path`.
    const repo = path.join(temp, 'repo');
    const base = initRepoWithRealFix(repo);
    expect(() =>
      validateWorkspaceChangedPathsForFixes(
        'security-lifecycle',
        repo,
        base,
        reportWithPaths(['./src/foo.rs']),
      ),
    ).not.toThrow();
  });

  it('accepts a backslash-separated claim for a changed path', () => {
    // No single Rust counterpart: pins `normalize_claimed_path_for_comparison`
    // (a report authored on Windows), while the error keeps the reviewer's spelling.
    const repo = path.join(temp, 'repo');
    const base = initRepoWithRealFix(repo);
    expect(missingClaimedFixPaths(repo, base, reportWithPaths(['src\\foo.rs']))).toEqual([]);
    expect(missingClaimedFixPaths(repo, base, reportWithPaths(['src\\nope.rs']))).toEqual([
      'src\\nope.rs',
    ]);
  });

  it('is skipped when fixes_applied is empty', () => {
    // Replaces Rust `hallucination_guard_is_skipped_when_fixes_applied_is_empty`.
    const repo = path.join(temp, 'repo');
    const base = initRepoWithRealFix(repo);
    expect(() =>
      validateWorkspaceChangedPathsForFixes('idioms', repo, base, report({ summary: 'nothing' })),
    ).not.toThrow();
  });

  it('is skipped when no base was recorded', () => {
    // Replaces Rust `hallucination_guard_is_skipped_when_no_base_recorded`.
    const repo = path.join(temp, 'repo');
    initRepoWithRealFix(repo);
    expect(() =>
      validateWorkspaceChangedPathsForFixes(
        'idioms',
        repo,
        null,
        reportWithPaths(['src/missing.rs']),
      ),
    ).not.toThrow();
  });

  it('handles submodule pointer changes', () => {
    // Replaces Rust `hallucination_guard_handles_submodule_pointer_changes`.
    const { parent, base } = initRepoWithNamedSubmodule(temp, 'sub');
    const subRoot = path.join(parent, 'sub');
    fs.writeFileSync(path.join(subRoot, 'src', 'bar.rs'), '// reviewer bar\n');
    git(subRoot, ['add', 'src/bar.rs']);
    git(subRoot, ['commit', '-qm', 'review(security-lifecycle): tighten bar']);
    git(parent, ['add', 'sub']);
    git(parent, ['commit', '-qm', 'review(security-lifecycle): bump sub pointer']);

    expect(() =>
      validateWorkspaceChangedPathsForFixes(
        'security-lifecycle',
        parent,
        base,
        reportWithPaths(['sub/src/bar.rs']),
      ),
    ).not.toThrow();
  });

  it('rejects a submodule claim when the submodule pointer is unchanged', () => {
    // Replaces Rust `hallucination_guard_rejects_submodule_claim_when_submodule_pointer_unchanged`.
    const { parent, base } = initRepoWithNamedSubmodule(temp, 'sub');
    fs.writeFileSync(path.join(parent, 'README.md'), 'parent reviewer edit\n');
    git(parent, ['add', 'README.md']);
    git(parent, ['commit', '-qm', 'review(security-lifecycle): edit README']);

    const message = thrown(() =>
      validateWorkspaceChangedPathsForFixes(
        'security-lifecycle',
        parent,
        base,
        reportWithPaths(['sub/src/bar.rs']),
      ),
    );
    expect(message).toContain('sub/src/bar.rs');
  });

  it('accepts a platform submodule-internal path when the gitlink changed', () => {
    // Replaces Rust `hallucination_guard_accepts_platform_submodule_internal_path_when_gitlink_changed`.
    const { parent, base } = initRepoWithNamedSubmodule(temp, 'platform');
    const relative = commitPlatformDeviceHandlerFix(parent, 'platform');
    expect(() =>
      validateWorkspaceChangedPathsForFixes(
        'security-access-control',
        parent,
        base,
        reportWithPaths([`platform/${relative}`]),
      ),
    ).not.toThrow();
  });

  it('rejects an unrelated platform submodule-internal path', () => {
    // Replaces Rust `hallucination_guard_rejects_unrelated_platform_submodule_internal_path`.
    const { parent, base } = initRepoWithNamedSubmodule(temp, 'platform');
    commitPlatformDeviceHandlerFix(parent, 'platform');
    const claimed = 'platform/crates/ah-vault-sync/src/unrelated_device_handlers.rs';
    const message = thrown(() =>
      validateWorkspaceChangedPathsForFixes(
        'security-access-control',
        parent,
        base,
        reportWithPaths([claimed]),
      ),
    );
    expect(message).toContain(claimed);
  });

  it('rejects a platform submodule-internal path when the checkout lags the gitlink', () => {
    // Replaces Rust `hallucination_guard_rejects_platform_submodule_internal_path_when_checkout_lags_gitlink`.
    const { parent, base } = initRepoWithNamedSubmodule(temp, 'platform');
    const subbase = readSubmoduleSha(parent, base, 'platform');
    expect(subbase).not.toBeNull();
    const relative = commitPlatformDeviceHandlerFix(parent, 'platform');
    git(path.join(parent, 'platform'), ['checkout', '-q', subbase ?? '']);

    const claimed = `platform/${relative}`;
    const message = thrown(() =>
      validateWorkspaceChangedPathsForFixes(
        'security-access-control',
        parent,
        base,
        reportWithPaths([claimed]),
      ),
    );
    expect(message).toContain(claimed);
  });
});

// ---------------------------------------------------------------------------
// Gate steps and nudges
// ---------------------------------------------------------------------------

describe('gate steps and nudges', () => {
  it('formats the reviewer nudge with the spec text verbatim', () => {
    // Replaces Rust `format_reviewer_nudge_matches_spec_text_verbatim`.
    expect(formatReviewerNudge('/tmp/ah_review_result.json', "missing 'verdict' field")).toBe(
      'System Error: The output file `/tmp/ah_review_result.json` was not found ' +
        'or contains invalid JSON. Please ensure you write the final report to ' +
        "this file matching the required schema. Errors: missing 'verdict' field",
    );
    // Replacement patterns in the inputs are data, not `$&` directives.
    expect(formatReviewerNudge('a$&b', '$1')).toContain('`a$&b`');
    expect(formatReviewerNudge('a$&b', '$1').endsWith('Errors: $1')).toBe(true);
  });

  it('attempt context preserves the previous report and patch', () => {
    // Replaces Rust `reviewer_nudge_attempt_context_preserves_previous_report_and_patch`.
    const reportFile = path.join(temp, 'security-lifecycle.json');
    const patch = path.join(temp, 'security-lifecycle.patch');
    fs.writeFileSync(
      reportFile,
      '{"summary":"fixed","fixes_applied":[{"path":"src/lib.rs","verification":"tests pass"}],"blocking_issues":[],"warnings":[],"verdict":"pass"}',
    );
    fs.writeFileSync(patch, 'From abc Mon Sep 17 00:00:00 2001\npatch body\n');

    const reportBackup = backupExistingReviewerArtifact(reportFile, 1);
    const patchBackup = backupExistingReviewerArtifact(patch, 1);
    const previousReport = readTextArtifactExcerpt(reportFile, 1024);
    const context = formatReviewerNudgeAttemptContext(
      reportFile,
      reportBackup,
      previousReport,
      patch,
      patchBackup,
      fs.statSync(patch).size,
    );

    expect(reportBackup !== null && fs.existsSync(reportBackup)).toBe(true);
    expect(patchBackup !== null && fs.existsSync(patchBackup)).toBe(true);
    expect(reportBackup).toBe(`${reportFile}.attempt-1.before-nudge`);
    expect(context).toContain('Previous report content');
    expect(context).toContain('concrete automated verification');
    expect(context).toContain('Do not replace a real fix report with empty `fixes_applied`');
  });

  it('backs up and excerpts only what exists, and truncates by bytes', () => {
    // No single Rust counterpart: the absent/oversized arms of
    // `backup_existing_reviewer_artifact` and `read_text_artifact_excerpt`.
    const absent = path.join(temp, 'absent.json');
    expect(backupExistingReviewerArtifact(absent, 2)).toBeNull();
    expect(readTextArtifactExcerpt(absent, 10)).toBeNull();
    expect(backupExistingReviewerArtifact(temp, 2)).toBeNull();

    const big = path.join(temp, 'big.txt');
    fs.writeFileSync(big, 'abcdef');
    expect(readTextArtifactExcerpt(big, 4)).toBe(
      'abcd\n\n[truncated after 4 bytes; original size 6 bytes]',
    );
    expect(reviewerNudgeBackupPath('dir/r.json', 3)).toBe('dir/r.json.attempt-3.before-nudge');
    expect(reviewerNudgeBackupPath('r.json', 1)).toBe('r.json.attempt-1.before-nudge');
  });

  it('prepares the follow-up prompt beside the original, owner-only', () => {
    // No single Rust counterpart: the prompt half of `deliver_reviewer_nudge`.
    const prompts = path.join(temp, 'prompts');
    fs.mkdirSync(prompts);
    const promptFile = path.join(prompts, 'security-auth.prompt.md');
    fs.writeFileSync(promptFile, 'ORIGINAL PROMPT');
    const outputFile = path.join(temp, 'security-auth.json');
    fs.writeFileSync(outputFile, '{"verdict":');
    const patchFile = path.join(temp, 'security-auth.patch');
    fs.writeFileSync(patchFile, 'patch body\n');
    const plan: GatePlan = {
      reviewer: 'security-auth',
      outputFile,
      promptFile,
      execPath: temp,
      baseCommit: null,
      remotePatchFile: patchFile,
    };

    const nudge = prepareReviewerNudge(plan, 2, 'bad json');

    expect(nudge.promptFile).toBe(path.join(prompts, 'security-auth.nudge-2.prompt.md'));
    expect(fs.readFileSync(nudge.promptFile, 'utf8')).toBe(nudge.prompt);
    if (process.platform !== 'win32') {
      expect(fs.statSync(nudge.promptFile).mode & 0o777).toBe(0o600);
    }
    const expectedContext = formatReviewerNudgeAttemptContext(
      outputFile,
      `${outputFile}.attempt-2.before-nudge`,
      '{"verdict":',
      patchFile,
      `${patchFile}.attempt-2.before-nudge`,
      11,
    );
    expect(nudge.prompt).toBe(
      `ORIGINAL PROMPT\n\n---\n\n# SYSTEM FOLLOW-UP (attempt #2)\n\n${formatReviewerNudge(outputFile, 'bad json')}\n\n${expectedContext}\n`,
    );
    expect(fs.existsSync(`${outputFile}.attempt-2.before-nudge`)).toBe(true);
    expect(fs.existsSync(`${patchFile}.attempt-2.before-nudge`)).toBe(true);
    expect(() => prepareReviewerNudge(plan, 0, 'x')).toThrow(RangeError);
    expect(() => prepareReviewerNudge({ ...plan, reviewer: '../x' }, 1, 'x')).toThrow(
      'cannot name a nudge prompt file',
    );
  });

  it('checks a missing report as a gate failure carrying the read error', () => {
    // No single Rust counterpart: `check_reviewer_report`'s error arm.
    const outputFile = path.join(temp, 'none.json');
    expect(
      checkReviewerReport({
        reviewer: 'idioms',
        outputFile,
        promptFile: path.join(temp, 'p.md'),
        execPath: temp,
        baseCommit: null,
        remotePatchFile: null,
      }),
    ).toEqual({
      valid: false,
      error: `failed to read review report ${outputFile}: No such file or directory (os error 2)`,
    });
  });

  it('accepts a report and prints the verdict line, or throws the chained error', () => {
    // No single Rust counterpart: `accept_reviewer_report`.
    const repo = path.join(temp, 'repo');
    const base = initRepoWithRealFix(repo);
    const outputFile = path.join(temp, 'report.json');
    fs.writeFileSync(outputFile, JSON.stringify(reportWithPaths(['src/foo.rs'])));
    const plan: GatePlan = {
      reviewer: 'security-lifecycle',
      outputFile,
      promptFile: path.join(temp, 'p.md'),
      execPath: repo,
      baseCommit: base,
      remotePatchFile: null,
    };
    const log = vi.spyOn(console, 'log').mockImplementation(() => {});

    expect(acceptReviewerReport(plan, true).verdict).toBe('pass');
    expect(log).toHaveBeenCalledWith(`security-lifecycle reviewer verdict: pass (${outputFile})`);

    fs.writeFileSync(outputFile, JSON.stringify(reportWithPaths(['src/missing.rs'])));
    expect(thrown(() => acceptReviewerReport(plan, true))).toContain('[src/missing.rs]');
    // Without the fix-artifact gates the same report is accepted.
    expect(acceptReviewerReport(plan, false).verdict).toBe('pass');

    fs.rmSync(outputFile);
    expect(thrown(() => acceptReviewerReport(plan, false))).toBe(
      `security-lifecycle reviewer did not produce a valid report at ${outputFile}: ` +
        `failed to read review report ${outputFile}: No such file or directory (os error 2)`,
    );
  });

  it('exports the nudge budget and context cap', () => {
    expect(REVIEWER_NUDGE_BUDGET).toBe(3);
    expect(REVIEWER_NUDGE_CONTEXT_MAX_BYTES).toBe(16 * 1024);
  });
});
