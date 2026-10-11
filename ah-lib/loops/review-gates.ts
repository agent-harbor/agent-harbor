/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The gates a reviewer's report must pass before `ah review` accepts it, and
 * the nudge a reviewer is sent when it fails one.
 *
 * Ported from the retired Rust implementation in
 * `crates/ah-cli/src/review/machinery.rs` (`read_review_report`,
 * `validate_review_report`, the security-verification check, the fix-artifact
 * gates, `check_reviewer_report`, `accept_reviewer_report` and the prompt half
 * of `deliver_reviewer_nudge`). Every error message is reproduced as the Rust
 * gates rendered it (`format!("{err:#}")`: each context layer, outermost first,
 * joined by ": "), because those messages are quoted back to the reviewer
 * verbatim inside the spec-mandated nudge
 * (`specs/Long-Horizon-Task-Execution.md`, "System Error: …"): a reviewer acts
 * on that text, so changing it changes reviewer behaviour.
 *
 * The gates, in the order a report meets them:
 *
 * 1. The report exists and parses into the report schema.
 * 2. A PASSING security report cites automated verification for every fix.
 * 3. A report claiming fixes has a commit beyond the reviewer's base
 *    (fix-without-commit guard) — or, for a VM/devcontainer reviewer, a
 *    non-empty `git format-patch` handoff.
 * 4. Every claimed fix path is in the real `<base>..HEAD` diff, recursing into
 *    a submodule whose gitlink moved (hallucination guard).
 *
 * What is NOT here: launching or relaunching the reviewer. A nudge is prepared
 * ({@link prepareReviewerNudge}) and handed back to the loop, which owns the
 * session.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as path from 'path';
import { writeOwnerOnlyFile } from './review-isolation.js';
import { errorMessage, withContext } from './review-prompts.js';

// ---------------------------------------------------------------------------
// The report
// ---------------------------------------------------------------------------

/**
 * A reviewer's JSON report, as the shared harness's schema defines it.
 *
 * Keys keep the snake_case spelling of the file on disk. Missing optional
 * strings read as `null` and missing arrays as `[]`, as the Rust
 * `#[serde(default)]` struct did. Array entries are kept as arbitrary JSON:
 * only `path` and `verification` of a fix are ever inspected, and only when
 * they are strings.
 */
export interface ReviewReport {
  summary: string | null;
  fixes_applied: unknown[];
  blocking_issues: unknown[];
  warnings: unknown[];
  verdict: string | null;
}

/** serde's description of an unexpected JSON value, for schema errors. */
function describeJsonValue(value: unknown): string {
  if (value === null) return 'null';
  if (Array.isArray(value)) return 'sequence';
  switch (typeof value) {
    case 'boolean':
      return `boolean \`${value}\``;
    case 'number':
      return Number.isInteger(value) ? `integer \`${value}\`` : `floating point \`${value}\``;
    case 'string':
      return `string ${JSON.stringify(value)}`;
    case 'object':
      return 'map';
    default:
      return typeof value;
  }
}

/** An optional string field: absent and `null` both mean "not given". */
function optionalString(record: Record<string, unknown>, key: string): string | null {
  const value = record[key];
  if (value === undefined || value === null) return null;
  if (typeof value === 'string') return value;
  throw new Error(`invalid type: ${describeJsonValue(value)}, expected a string`);
}

/** A defaulted array field: absent means `[]`; `null` is a type error, as in serde. */
function defaultedArray(record: Record<string, unknown>, key: string): unknown[] {
  const value = record[key];
  if (value === undefined) return [];
  if (Array.isArray(value)) return value;
  throw new Error(`invalid type: ${describeJsonValue(value)}, expected a sequence`);
}

/** Parse a report body into the schema, throwing serde-style schema errors. */
function parseReviewReport(content: string): ReviewReport {
  const parsed: unknown = JSON.parse(content);
  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new Error(`invalid type: ${describeJsonValue(parsed)}, expected struct ReviewReport`);
  }
  const record = parsed as Record<string, unknown>;
  return {
    summary: optionalString(record, 'summary'),
    fixes_applied: defaultedArray(record, 'fixes_applied'),
    blocking_issues: defaultedArray(record, 'blocking_issues'),
    warnings: defaultedArray(record, 'warnings'),
    verdict: optionalString(record, 'verdict'),
  };
}

/**
 * Read and parse a reviewer report.
 *
 * Throws `failed to read review report <file>: <io error>` or
 * `failed to parse review report <file>: <parse/schema error>`. The cause text
 * is JavaScript's (`JSON.parse`'s syntax message; schema errors without
 * serde's `at line L column C` suffix), since serde_json's exact wording has no
 * TypeScript equivalent.
 */
export function readReviewReport(file: string): ReviewReport {
  const content = withContext(`failed to read review report ${file}`, () =>
    fs.readFileSync(file, 'utf8'),
  );
  return withContext(`failed to parse review report ${file}`, () => parseReviewReport(content));
}

/** ASCII-only lowercase, matching Rust's `to_ascii_lowercase`. */
function asciiLowercase(text: string): string {
  return text.replace(/[A-Z]/g, ch => ch.toLowerCase());
}

/**
 * Whether a report passes: verdict `pass` (ASCII case-insensitive) and no
 * blocking issues. A missing verdict is never a pass.
 */
export function isPassingReport(report: ReviewReport): boolean {
  return (
    report.blocking_issues.length === 0 &&
    report.verdict !== null &&
    asciiLowercase(report.verdict) === 'pass'
  );
}

/** A string field of a JSON object entry, or `undefined` for anything else. */
function stringField(entry: unknown, key: string): string | undefined {
  if (entry === null || typeof entry !== 'object' || Array.isArray(entry)) return undefined;
  const value = (entry as Record<string, unknown>)[key];
  return typeof value === 'string' ? value : undefined;
}

/** `security` and every focused `security-*` reviewer. */
export function isSecurityReviewer(reviewer: string): boolean {
  return reviewer === 'security' || reviewer.startsWith('security-');
}

/**
 * Whether a fix's `verification` text cites automated proof.
 *
 * A weak marker ("manual inspection", "not run", …) disqualifies the text even
 * when it also names a test, because "unit test not run" is not verification;
 * otherwise one strong marker (a test kind or a test-runner command) suffices.
 */
export function securityFixVerificationIsStrong(verification: string): boolean {
  const normalized = asciiLowercase(verification);
  if (normalized.trim().length === 0) {
    return false;
  }

  const weakMarkers = [
    'manual inspection',
    'manually inspected',
    'manual review',
    'visual inspection',
    'not run',
    'not executed',
    'could not run',
    'unable to run',
    'no test',
    'without tests',
    'n/a',
  ];
  if (weakMarkers.some(marker => normalized.includes(marker))) {
    return false;
  }

  const strongMarkers = [
    'automated',
    'regression test',
    'attack test',
    'negative test',
    'integration test',
    'unit test',
    'e2e test',
    'just test',
    'cargo test',
    'nextest',
    'pytest',
    'npm test',
    'yarn test',
    'pnpm test',
    'go test',
    'rspec',
  ];
  return strongMarkers.some(marker => normalized.includes(marker));
}

/**
 * A PASSING security report must prove every fix with automated verification.
 * A failing report is not held to it: its fixes are not being accepted as
 * sufficient anyway.
 */
export function validateSecurityReviewReport(report: ReviewReport): void {
  if (!isPassingReport(report)) {
    return;
  }

  report.fixes_applied.forEach((fix, index) => {
    const verification = (stringField(fix, 'verification') ?? '').trim();
    if (!securityFixVerificationIsStrong(verification)) {
      const fixPath = stringField(fix, 'path') ?? '<unknown>';
      throw new Error(
        `security fix #${index} for ${fixPath} does not cite automated verification; ` +
          'security fixes must be proven by a regression test or concrete test command, ' +
          'not manual inspection',
      );
    }
  });
}

/** The schema-level checks every reviewer's report gets. Throws on failure. */
export function validateReviewReport(reviewer: string, report: ReviewReport): void {
  if (isSecurityReviewer(reviewer)) {
    validateSecurityReviewReport(report);
  }
}

// ---------------------------------------------------------------------------
// git
// ---------------------------------------------------------------------------

/** What one `git` invocation produced. */
interface GitOutput {
  /** True only for a normal exit with status 0 (a signal is a failure). */
  success: boolean;
  stdout: string;
  stderr: string;
}

/**
 * Generous ceiling on captured output. `spawnSync`'s 1 MiB default would turn
 * a long `git log` or a large `--name-only` diff into a spurious failure.
 */
const GIT_MAX_BUFFER = 256 * 1024 * 1024;

/**
 * Run `git -C <dir> <args…>` and capture its output.
 *
 * Throws only when git could not be RUN (missing binary, buffer overflow) —
 * the analogue of `Command::output()` failing; a non-zero exit is returned for
 * the caller to judge, because several gates treat it as an answer rather than
 * an error. Output is decoded lossily, as `String::from_utf8_lossy` did.
 */
function runGit(dir: string, args: string[]): GitOutput {
  const result = spawnSync('git', ['-C', dir, ...args], {
    encoding: 'utf8',
    maxBuffer: GIT_MAX_BUFFER,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  if (result.error) {
    throw result.error;
  }
  return {
    success: result.status === 0,
    stdout: result.stdout ?? '',
    stderr: result.stderr ?? '',
  };
}

/** Rust's `str::lines`: split on `\n`, drop one trailing empty line, strip `\r`. */
function rustLines(text: string): string[] {
  if (text.length === 0) return [];
  const lines = text.split('\n');
  if (text.endsWith('\n')) lines.pop();
  return lines.map(line => (line.endsWith('\r') ? line.slice(0, -1) : line));
}

/** Rust's `trim_start_matches("./")`: every leading `./`, not just one. */
function stripLeadingDotSlash(text: string): string {
  let result = text;
  while (result.startsWith('./')) result = result.slice(2);
  return result;
}

/** Whether `workspace` has any commit in `<base>..HEAD`. */
export function workspaceHasCommitsSince(workspace: string, base: string): boolean {
  const range = `${base}..HEAD`;
  const output = withContext(
    `failed to run git log ${range} in reviewer workspace ${workspace}`,
    () => runGit(workspace, ['log', '--pretty=%H', range]),
  );
  if (!output.success) {
    throw new Error(
      `reviewer workspace at ${workspace} could not be diffed against base ${base}: ` +
        output.stderr.trim(),
    );
  }
  return rustLines(output.stdout).some(line => line.trim().length > 0);
}

/** The commit a repository's HEAD names, or `null` when it names none. */
export function readGitHead(repo: string): string | null {
  const output = withContext(`failed to run \`git rev-parse HEAD\` in ${repo}`, () =>
    runGit(repo, ['rev-parse', 'HEAD']),
  );
  if (!output.success) {
    return null;
  }
  const sha = output.stdout.trim();
  return sha.length === 0 ? null : sha;
}

/**
 * The SHA the superproject's tree at `treeish` records for the gitlink at
 * `subDir`. `null` when the entry is absent or is not a gitlink (mode 160000);
 * throws only when git could not be run.
 */
export function readSubmoduleSha(
  workspace: string,
  treeish: string,
  subDir: string,
): string | null {
  const output = withContext(
    `failed to run \`git ls-tree ${treeish} -- ${subDir}\` in ${workspace}`,
    () => runGit(workspace, ['ls-tree', treeish, '--', subDir]),
  );
  if (!output.success) {
    return null;
  }
  // Format: `<mode> <type> <sha>\t<path>`. We want mode 160000 (commit).
  for (const line of rustLines(output.stdout)) {
    const tab = line.indexOf('\t');
    const meta = tab === -1 ? line : line.slice(0, tab);
    const [mode = '', kind = '', sha = ''] = meta.split(/\s+/).filter(field => field.length > 0);
    if (mode === '160000' && kind === 'commit' && sha.length > 0) {
      return sha;
    }
  }
  return null;
}

/**
 * The paths `git diff --name-only <base>..HEAD` reports. A submodule pointer
 * bump surfaces as one entry naming the submodule directory.
 */
export function collectWorkspaceChangedPaths(workspace: string, base: string): Set<string> {
  const range = `${base}..HEAD`;
  const output = withContext(
    `failed to run \`git diff --name-only ${range}\` in ${workspace}`,
    () => runGit(workspace, ['diff', '--name-only', range]),
  );
  if (!output.success) {
    throw new Error(
      `\`git diff --name-only ${range}\` failed in ${workspace}: ${output.stderr.trim()}`,
    );
  }
  return new Set(
    rustLines(output.stdout)
      .filter(line => line.trim().length > 0)
      .map(stripLeadingDotSlash),
  );
}

// ---------------------------------------------------------------------------
// Claimed fix paths: the hallucination guard
// ---------------------------------------------------------------------------

/**
 * The non-blank `fixes_applied[].path` strings, trimmed and with any leading
 * `./` removed. Entries without a string `path` claim nothing checkable and are
 * skipped.
 */
export function claimedFixPaths(report: ReviewReport): string[] {
  const claimed: string[] = [];
  for (const fix of report.fixes_applied) {
    const fixPath = stringField(fix, 'path');
    if (fixPath === undefined) continue;
    const trimmed = fixPath.trim();
    if (trimmed.length === 0) continue;
    claimed.push(stripLeadingDotSlash(trimmed));
  }
  return claimed;
}

/**
 * Coerce a claimed path to the forward-slash form `git diff --name-only` emits
 * on every platform, so a report authored on Windows is not rejected over a
 * purely cosmetic separator mismatch.
 */
export function normalizeClaimedPathForComparison(claimed: string): string {
  return claimed.replace(/\\/g, '/');
}

/** Where a claimed path stands relative to the submodules the diff moved. */
export type SubmodulePathStatus =
  /** Under a moved submodule AND in that submodule's `<subbase>..<subhead>` diff. */
  | 'PresentInSubmoduleDiff'
  /** Not under any changed entry that is a gitlink. */
  | 'NotASubmodulePath'
  /** Under a submodule whose gitlink did NOT move: nothing was committed there. */
  | 'SubmoduleUnchanged'
  /** The gitlink moved but the path is not in the submodule's diff (or it cannot be checked). */
  | 'MissingFromSubmoduleDiff';

/**
 * The submodule-aware branch of the hallucination guard.
 *
 * If `claimed` is `<sub>/<rest>` for the longest `<sub>` in the superproject's
 * changed set, confirm `<sub>` is a gitlink at both the superproject base and
 * HEAD, that it moved, that the checked-out submodule is at exactly the commit
 * HEAD records, and that `<rest>` is in the submodule's `<subbase>..HEAD` diff.
 * Every "cannot tell" is answered `MissingFromSubmoduleDiff`: an unverifiable
 * claim must not be green-lit.
 */
export function claimedPathInsideChangedSubmodule(
  workspace: string,
  superbase: string,
  claimed: string,
  superprojectChanged: ReadonlySet<string>,
): SubmodulePathStatus {
  // Longest changed entry that is a strict directory prefix of the claim
  // (longest, so a nested submodule wins over its parent).
  let subDir: string | undefined;
  for (const entry of superprojectChanged) {
    if (claimed.startsWith(`${entry}/`) && (subDir === undefined || entry.length > subDir.length)) {
      subDir = entry;
    }
  }
  if (subDir === undefined) {
    return 'NotASubmodulePath';
  }

  // `git ls-tree` rather than `.gitmodules`, so this works whether or not the
  // worktree carries a `.gitmodules` file.
  const subbase = readSubmoduleSha(workspace, superbase, subDir);
  if (subbase === null) return 'NotASubmodulePath';
  const subhead = readSubmoduleSha(workspace, 'HEAD', subDir);
  if (subhead === null) return 'NotASubmodulePath';
  if (subbase === subhead) {
    return 'SubmoduleUnchanged';
  }

  const subRoot = path.join(workspace, subDir);
  if (!fs.existsSync(subRoot)) {
    // Not checked out here: the inner diff cannot be resolved.
    return 'MissingFromSubmoduleDiff';
  }
  const checkedOutSubhead = readGitHead(subRoot);
  if (checkedOutSubhead === null || checkedOutSubhead !== subhead) {
    // The committed gitlink and the checkout disagree; validate only the exact
    // submodule commit the superproject records.
    return 'MissingFromSubmoduleDiff';
  }

  const subRange = `${subbase}..HEAD`;
  const output = withContext(
    `failed to run \`git diff --name-only ${subRange}\` inside submodule ${subRoot}`,
    () => runGit(subRoot, ['diff', '--name-only', subRange]),
  );
  if (!output.success) {
    // e.g. a shallow submodule that lacks the base commit: unverified.
    return 'MissingFromSubmoduleDiff';
  }
  const rest = claimed.slice(subDir.length + 1);
  return rustLines(output.stdout).some(line => line.trim() === rest)
    ? 'PresentInSubmoduleDiff'
    : 'MissingFromSubmoduleDiff';
}

/**
 * The claimed fix paths that are NOT in the workspace's `<base>..HEAD` diff
 * (submodule-aware), in the reviewer's own spelling so the error quotes back
 * exactly what the reviewer wrote.
 */
export function missingClaimedFixPaths(
  workspace: string,
  base: string,
  report: ReviewReport,
): string[] {
  const claimedPaths = claimedFixPaths(report);
  if (claimedPaths.length === 0) {
    return [];
  }
  const changed = withContext(
    `failed to enumerate reviewer workspace diff against base ${base} at ${workspace}`,
    () => collectWorkspaceChangedPaths(workspace, base),
  );

  const missing: string[] = [];
  for (const claimed of claimedPaths) {
    const comparisonKey = normalizeClaimedPathForComparison(claimed);
    if (changed.has(comparisonKey)) continue;
    if (
      claimedPathInsideChangedSubmodule(workspace, base, comparisonKey, changed) ===
      'PresentInSubmoduleDiff'
    ) {
      continue;
    }
    missing.push(claimed);
  }
  return missing;
}

// ---------------------------------------------------------------------------
// Fix-artifact gates
// ---------------------------------------------------------------------------

/**
 * Fix-without-commit guard: a report claiming fixes needs at least one commit
 * beyond the recorded base, because the coordinator merges fixes from the
 * reviewer's commits — an uncommitted fix would be silently lost
 * (`specs/Long-Horizon-Task-Execution.md`). With no recorded base (a non-git
 * working copy) there is nothing to check against and the guard is a no-op.
 */
export function validateWorkspaceHasCommitForFixes(
  reviewer: string,
  workspace: string,
  baseCommit: string | null | undefined,
  report: ReviewReport,
): void {
  if (report.fixes_applied.length === 0) return;
  if (baseCommit === null || baseCommit === undefined) return;
  const hasCommits = withContext(
    `${reviewer} reviewer could not prove committed fixes in ${workspace}`,
    () => workspaceHasCommitsSince(workspace, baseCommit),
  );
  if (hasCommits) return;
  throw new Error(
    `${reviewer} reviewer reported ${report.fixes_applied.length} fix(es) in fixes_applied but the workspace at ${workspace} has no commits beyond base ${baseCommit}. ` +
      `The reviewer must \`git add\` + \`git commit -m "review(${reviewer}): <summary>"\` BEFORE writing the JSON report so the supervisor can merge the fix.`,
  );
}

/**
 * Hallucination guard: every claimed fix path must be a real edit in the
 * reviewer's `<base>..HEAD` diff. The commit guard alone passes a report whose
 * paths were never touched as long as SOME commit exists. No-op without fixes
 * or without a recorded base.
 */
export function validateWorkspaceChangedPathsForFixes(
  reviewer: string,
  workspace: string,
  baseCommit: string | null | undefined,
  report: ReviewReport,
): void {
  if (report.fixes_applied.length === 0) return;
  if (baseCommit === null || baseCommit === undefined) return;

  const missing = missingClaimedFixPaths(workspace, baseCommit, report);
  if (missing.length === 0) return;

  throw new Error(
    `${reviewer} reviewer report lists ${missing.length} fix path(s) that are not present in the workspace's actual git diff against base ${baseCommit} at ${workspace}: [${missing.join(', ')}]. ` +
      'Either make the edit in this turn and commit it, or remove the bogus entries from fixes_applied.',
  );
}

/**
 * A VM/devcontainer reviewer that claims fixes must have left a non-empty
 * `git format-patch` bundle at the handoff path: that file is the only way its
 * commits reach the coordinator. No-op without fixes, base or handoff path.
 */
export function validateRemotePatchHandoffForFixes(
  reviewer: string,
  baseCommit: string | null | undefined,
  remotePatchFile: string | null | undefined,
  report: ReviewReport,
): void {
  if (report.fixes_applied.length === 0) return;
  if (baseCommit === null || baseCommit === undefined) return;
  if (remotePatchFile === null || remotePatchFile === undefined) return;

  const stats = withContext(
    `${reviewer} reviewer reported fixes from a remote VM/devcontainer, but the collected patch handoff file ${remotePatchFile} was not found`,
    () => fs.statSync(remotePatchFile),
  );
  if (stats.size === 0) {
    throw new Error(
      `${reviewer} reviewer reported fixes from a remote VM/devcontainer, but the collected patch handoff file ${remotePatchFile} is empty. ` +
        `The reviewer must run \`git format-patch --stdout ${baseCommit}..HEAD > ${remotePatchFile}\` in the remote workspace before writing the JSON report.`,
    );
  }
}

/**
 * Apply a remote reviewer's collected patch to `workspace` with
 * `git am --3way`, unless the workspace already carries the claimed fixes.
 *
 * "Already carries" is commits beyond base AND every claimed path in the diff:
 * commits alone are not enough, because the coordinator's own unrelated work
 * since base must not be mistaken for the reviewer's fix. A failed apply is
 * aborted so the checkout is not left mid-`am`.
 */
export function applyCollectedRemotePatchIfNeeded(
  reviewer: string,
  workspace: string,
  baseCommit: string | null | undefined,
  remotePatchFile: string | null | undefined,
  report: ReviewReport,
): void {
  if (report.fixes_applied.length === 0) return;
  if (baseCommit === null || baseCommit === undefined) return;
  if (remotePatchFile === null || remotePatchFile === undefined) return;
  if (
    workspaceHasCommitsSince(workspace, baseCommit) &&
    missingClaimedFixPaths(workspace, baseCommit, report).length === 0
  ) {
    return;
  }

  validateRemotePatchHandoffForFixes(reviewer, baseCommit, remotePatchFile, report);

  const output = withContext(
    `failed to run git am for collected remote reviewer patch ${remotePatchFile} in ${workspace}`,
    () => runGit(workspace, ['am', '--3way', remotePatchFile]),
  );
  if (!output.success) {
    // Best effort, as in Rust: the abort's own outcome cannot make the
    // reported failure any more accurate. Its output is discarded rather than
    // inherited so the coordinator's console stays quiet.
    spawnSync('git', ['-C', workspace, 'am', '--abort'], { stdio: 'ignore' });
    throw new Error(
      `${reviewer} reviewer produced collected patch ${remotePatchFile}, but applying it to ${workspace} failed:\n` +
        `stdout:\n${output.stdout.trim()}\nstderr:\n${output.stderr.trim()}`,
    );
  }

  if (!workspaceHasCommitsSince(workspace, baseCommit)) {
    throw new Error(
      `${reviewer} reviewer collected patch ${remotePatchFile} applied without producing a commit beyond base ${baseCommit}`,
    );
  }
}

/**
 * The fix-artifact gates of acceptance: apply a remote reviewer's patch when
 * there is one, then require the commit and the claimed paths.
 */
export function validateOrApplyReviewerFixArtifacts(
  reviewer: string,
  workspace: string,
  baseCommit: string | null | undefined,
  remotePatchFile: string | null | undefined,
  report: ReviewReport,
): void {
  if (remotePatchFile !== null && remotePatchFile !== undefined) {
    applyCollectedRemotePatchIfNeeded(reviewer, workspace, baseCommit, remotePatchFile, report);
  }
  validateWorkspaceHasCommitForFixes(reviewer, workspace, baseCommit, report);
  validateWorkspaceChangedPathsForFixes(reviewer, workspace, baseCommit, report);
}

// ---------------------------------------------------------------------------
// One reviewer's gate steps
// ---------------------------------------------------------------------------

/** What the gates need to know about one reviewer. */
export interface GatePlan {
  reviewer: string;
  /** The report path as the coordinator reads it. */
  outputFile: string;
  /** The reviewer's original prompt file; nudge prompts are written beside it. */
  promptFile: string;
  /** The workspace the reviewer worked in. */
  execPath: string;
  /** HEAD when the workspace was prepared; `null` for a non-git working copy. */
  baseCommit: string | null;
  /** The patch-handoff path of a VM/devcontainer reviewer, else `null`. */
  remotePatchFile: string | null;
}

/**
 * Read and judge a reviewer's report once: the schema gate's check.
 *
 * `valid: false` carries the text the nudge quotes back — a missing or
 * malformed report, a weak security verification, a fix without a commit, a
 * claimed path never touched, or (remote reviewer) a fix with no patch
 * handoff — all things a relaunched reviewer can correct. A remote reviewer is
 * held to the handoff only: its commits are not in `execPath`, and applying
 * its patch here would mutate the caller's checkout from inside a check.
 */
export function checkReviewerReport(
  plan: GatePlan,
): { valid: true; report: ReviewReport } | { valid: false; error: string } {
  try {
    const report = readReviewReport(plan.outputFile);
    validateReviewReport(plan.reviewer, report);
    if (plan.remotePatchFile !== null) {
      validateRemotePatchHandoffForFixes(
        plan.reviewer,
        plan.baseCommit,
        plan.remotePatchFile,
        report,
      );
      return { valid: true, report };
    }
    validateWorkspaceHasCommitForFixes(plan.reviewer, plan.execPath, plan.baseCommit, report);
    validateWorkspaceChangedPathsForFixes(plan.reviewer, plan.execPath, plan.baseCommit, report);
    return { valid: true, report };
  } catch (error) {
    return { valid: false, error: errorMessage(error) };
  }
}

/**
 * Accept the report a reviewer finished with, or throw why it cannot be.
 *
 * The last gate, once nudging has stopped: re-read and re-validate, and when
 * `checkFixArtifacts` (the reviewer had a workspace of its own) run the
 * fix-artifact gates, which for a remote reviewer APPLY its patch to the
 * caller's checkout — a coordinator step, because a host-side conflict is not
 * something a relaunched remote agent can repair. Prints the verdict line
 * operators have always seen.
 */
export function acceptReviewerReport(plan: GatePlan, checkFixArtifacts: boolean): ReviewReport {
  const report = withContext(
    `${plan.reviewer} reviewer did not produce a valid report at ${plan.outputFile}`,
    () => readReviewReport(plan.outputFile),
  );
  validateReviewReport(plan.reviewer, report);
  if (checkFixArtifacts) {
    validateOrApplyReviewerFixArtifacts(
      plan.reviewer,
      plan.execPath,
      plan.baseCommit,
      plan.remotePatchFile,
      report,
    );
  }
  console.log(
    `${plan.reviewer} reviewer verdict: ${report.verdict ?? 'missing'} (${plan.outputFile})`,
  );
  return report;
}

// ---------------------------------------------------------------------------
// Nudges
// ---------------------------------------------------------------------------

/**
 * How many nudges a reviewer is worth before its run is an infrastructure
 * failure: the spec's "up to a configured limit (e.g., 3 retries)".
 */
export const REVIEWER_NUDGE_BUDGET = 3;

/** Cap on the previous report quoted back in a nudge. */
export const REVIEWER_NUDGE_CONTEXT_MAX_BYTES = 16 * 1024;

/**
 * The spec-mandated nudge text (`specs/Long-Horizon-Task-Execution.md`),
 * verbatim modulo the two substitutions, so a reviewer always receives the
 * same predictable signal. Substituted in sequence, as the Rust did.
 */
export function formatReviewerNudge(outputFile: string, validationErrors: string): string {
  const template =
    'System Error: The output file `{output_file}` was not found or ' +
    'contains invalid JSON. Please ensure you write the final report ' +
    'to this file matching the required schema. Errors: ' +
    '{validation_errors}';
  // Replace-all, in sequence, exactly like Rust's `str::replace` chain (and
  // never interpreting `$&`-style patterns in the substituted values).
  return template
    .split('{output_file}')
    .join(outputFile)
    .split('{validation_errors}')
    .join(validationErrors);
}

/**
 * `<dir>/<name>.attempt-<N>.before-nudge` beside `artifact` (Rust's
 * `with_file_name`): where an artifact is preserved before a nudge.
 */
export function reviewerNudgeBackupPath(artifact: string, attempt: number): string {
  const trimmed = artifact.replace(/[/\\]+$/, '');
  const base = path.basename(trimmed);
  const hasName = base.length > 0 && base !== '.' && base !== '..';
  const backupName = `${hasName ? base : 'artifact'}.attempt-${attempt}.before-nudge`;
  return hasName
    ? `${trimmed.slice(0, trimmed.length - base.length)}${backupName}`
    : path.join(trimmed, backupName);
}

/** Whether `error` is a "no such file" from the file system. */
function isNotFound(error: unknown): boolean {
  return error instanceof Error && (error as NodeJS.ErrnoException).code === 'ENOENT';
}

/**
 * Copy an existing regular-file artifact to its backup path before a nudge, so
 * a relaunch that makes things worse cannot destroy the evidence. `null` when
 * there is nothing to back up.
 */
export function backupExistingReviewerArtifact(artifact: string, attempt: number): string | null {
  let stats: fs.Stats;
  try {
    stats = fs.statSync(artifact);
  } catch (error) {
    if (isNotFound(error)) return null;
    throw new Error(
      `failed to inspect reviewer artifact ${artifact} before nudge attempt ${attempt}: ${errorMessage(error)}`,
      { cause: error },
    );
  }
  if (!stats.isFile()) return null;
  const backup = reviewerNudgeBackupPath(artifact, attempt);
  withContext(
    `failed to back up reviewer artifact ${artifact} before nudge attempt ${attempt}`,
    () => fs.copyFileSync(artifact, backup),
  );
  return backup;
}

/**
 * Up to `maxBytes` of a text artifact (decoded lossily), with a marker naming
 * the original size when it was cut; `null` when the file does not exist.
 */
export function readTextArtifactExcerpt(artifact: string, maxBytes: number): string | null {
  let bytes: Buffer;
  try {
    bytes = fs.readFileSync(artifact);
  } catch (error) {
    if (isNotFound(error)) return null;
    throw new Error(`failed to read reviewer artifact ${artifact}: ${errorMessage(error)}`, {
      cause: error,
    });
  }
  const truncated = bytes.length > maxBytes;
  let text = bytes.subarray(0, Math.min(bytes.length, maxBytes)).toString('utf8');
  if (truncated) {
    text += `\n\n[truncated after ${maxBytes} bytes; original size ${bytes.length} bytes]`;
  }
  return text;
}

/**
 * The "Previous Attempt Context" section of a nudge: where the previous report
 * and patch were (and are backed up), the previous report itself, and the
 * instruction not to trade a real fix for an empty one when only the wording
 * was rejected.
 */
export function formatReviewerNudgeAttemptContext(
  outputFile: string,
  outputBackup: string | null,
  previousReport: string | null,
  remotePatchFile: string | null,
  patchBackup: string | null,
  patchSize: number | null,
): string {
  let context = '## Previous Attempt Context\n\n';
  context += `- Previous report path: \`${outputFile}\`\n`;
  if (outputBackup !== null) {
    context += `- Previous report backup: \`${outputBackup}\`\n`;
  }
  if (remotePatchFile !== null) {
    context += `- Previous patch handoff path: \`${remotePatchFile}\`\n`;
    if (patchSize !== null) {
      context += `- Previous patch handoff size: ${patchSize} bytes\n`;
    }
    if (patchBackup !== null) {
      context += `- Previous patch backup: \`${patchBackup}\`\n`;
    }
  }
  context +=
    '\nIf the validator rejected only the report wording, keep the real committed fix and ' +
    'patch handoff intact, then rewrite the report with concrete automated verification. ' +
    'For security fixes, name the exact regression test or `just ...` command. Do not ' +
    'replace a real fix report with empty `fixes_applied`, an empty patch, or a generic ' +
    'failure report unless you have actually disproven the fix.\n';
  if (previousReport !== null) {
    context += '\nPrevious report content:\n\n```json\n';
    context += previousReport;
    if (!previousReport.endsWith('\n')) {
      context += '\n';
    }
    context += '```\n';
  }
  return context;
}

/** Size of a regular file, or `null` when it is absent, unreadable or not a file. */
function regularFileSize(file: string): number | null {
  try {
    const stats = fs.statSync(file);
    return stats.isFile() ? stats.size : null;
  } catch {
    return null;
  }
}

/**
 * Prepare one schema-gate nudge: back up the previous report and patch, build
 * the follow-up prompt — the ORIGINAL prompt, then a `# SYSTEM FOLLOW-UP
 * (attempt #N)` section with the spec-mandated text and the previous attempt's
 * context — and write it owner-only as `<reviewer>.nudge-<N>.prompt.md` beside
 * the original prompt file (inside the workspace the agent can read).
 *
 * `attempt` is the 1-based nudge number; it names the prompt and backup files
 * so a retry never tramples the previous turn's. Launching the reviewer with
 * the returned prompt is the caller's job.
 */
export function prepareReviewerNudge(
  plan: GatePlan,
  attempt: number,
  validationErrors: string,
): { prompt: string; promptFile: string } {
  if (!Number.isSafeInteger(attempt) || attempt < 1) {
    throw new RangeError(`nudge attempt must be a positive integer, got ${attempt}`);
  }
  // The reviewer name becomes a file name; one carrying a separator would write
  // the nudge prompt somewhere other than beside the original.
  if (plan.reviewer === '' || /[/\\\0]/.test(plan.reviewer)) {
    throw new Error(`reviewer name '${plan.reviewer}' cannot name a nudge prompt file`);
  }

  const nudge = formatReviewerNudge(plan.outputFile, validationErrors);
  const outputBackup = backupExistingReviewerArtifact(plan.outputFile, attempt);
  const previousReport = readTextArtifactExcerpt(plan.outputFile, REVIEWER_NUDGE_CONTEXT_MAX_BYTES);
  const patchSize = plan.remotePatchFile === null ? null : regularFileSize(plan.remotePatchFile);
  const patchBackup =
    plan.remotePatchFile === null
      ? null
      : backupExistingReviewerArtifact(plan.remotePatchFile, attempt);
  const attemptContext = formatReviewerNudgeAttemptContext(
    plan.outputFile,
    outputBackup,
    previousReport,
    plan.remotePatchFile,
    patchBackup,
    patchSize,
  );

  const parent = path.dirname(plan.promptFile);
  withContext(`failed to create nudge prompt dir ${parent}`, () =>
    fs.mkdirSync(parent, { recursive: true }),
  );
  const promptFile = path.join(parent, `${plan.reviewer}.nudge-${attempt}.prompt.md`);
  const originalBody = withContext(
    `failed to re-read original prompt ${plan.promptFile} for nudge`,
    () => fs.readFileSync(plan.promptFile, 'utf8'),
  );
  const prompt = `${originalBody}\n\n---\n\n# SYSTEM FOLLOW-UP (attempt #${attempt})\n\n${nudge}\n\n${attemptContext}\n`;
  withContext(`failed to write nudge prompt ${promptFile}`, () =>
    writeOwnerOnlyFile(promptFile, prompt),
  );
  return { prompt, promptFile };
}
