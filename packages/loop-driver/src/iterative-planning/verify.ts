/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Trust-but-verify primitives for the iterative-planning execution mode
 * (IP-M9).
 *
 * Reviewer reports are inputs, not commands. Per
 * `ah-lib/guides/Iterative-Planning-Pattern.md` "Why trust-but-verify the
 * reviewers": reviewers can cite drifted line numbers, propagate stale
 * findings, or misread surrounding context. The orchestrator must verify
 * load-bearing factual claims against ground truth before applying them.
 *
 * This module provides:
 *
 *   1. {@link verifyClaim} — given a {@link FileCitation} (`file:line` or
 *      `file:start-end` range), reads the actual content at that location
 *      and returns it so the orchestrator can compare against what the
 *      reviewer said.
 *   2. {@link applyEdit} — applies a unified-diff-style edit to a file,
 *      checking that the pre-image lines match the file's current content
 *      before writing the post-image. Aborts with a clear error if the
 *      pre-image does not match (someone modified the file out-of-band).
 *   3. {@link RejectedFinding} type — the structured record the
 *      orchestrator attaches to {@link IterationFindings} when it decides
 *      not to apply a reviewer claim because verification disagreed with
 *      the reviewer.
 *
 * Path resolution: a citation's `file` is resolved against the supplied
 * `repoRoot`. Absolute paths are used as-is. This mirrors the dispatcher's
 * `repoRoot` convention so the orchestrator does not have to juggle two
 * different roots.
 *
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M9
 * @see ah-lib/guides/Iterative-Planning-Pattern.md - "Why trust-but-verify"
 */

import { readFile, writeFile } from 'node:fs/promises';
import { isAbsolute, resolve } from 'node:path';

import type { Finding } from './findings.js';

// =============================================================================
// Citation + verification types
// =============================================================================

/**
 * A `file:line` (or `file:start-end` range) citation, as produced by a
 * reviewer when grounding a finding to a specific location in the
 * repository.
 *
 * - `file` is either an absolute path or a path relative to the
 *   orchestrator's `repoRoot` (set when constructing the verifier).
 * - `line` is 1-based. Omitted when the citation refers to the file as a
 *   whole.
 * - `endLine` is 1-based and inclusive. Omitted when the citation refers
 *   to a single line.
 */
export interface FileCitation {
  file: string;
  line?: number;
  endLine?: number;
}

/**
 * Result of {@link verifyClaim}. The `content` field holds the actual
 * text the file contains at the cited location, so the orchestrator can
 * compare it against what the reviewer claimed. When the file or line
 * range cannot be read, `content` is `null` and `error` describes why.
 */
export interface ClaimVerification {
  citation: FileCitation;
  /**
   * The actual content at the cited location. For a single-line citation,
   * the line's text (without the trailing newline). For a range, the
   * joined lines separated by `\n`. For a whole-file citation, the file's
   * full text. `null` when the file or line range could not be read.
   */
  content: string | null;
  /** Present when reading the file or extracting the lines failed. */
  error?: string;
}

/**
 * A reviewer finding that the orchestrator decided not to apply because
 * verification against ground truth disagreed with the reviewer's claim.
 *
 * Recorded in the iteration log so a future reviewer (or human auditor)
 * can see why the finding was rejected instead of re-litigating it. This
 * is the persistence side of the trust-but-verify discipline: every
 * rejection comes with the evidence that justified it.
 */
export interface RejectedFinding {
  /** The finding the reviewer emitted. */
  finding: Finding;
  /** Verbatim text of what the reviewer asserted. */
  reviewerClaim: string;
  /** Verbatim text returned by {@link verifyClaim} for the cited location. */
  groundTruth: string;
  /** Brief justification for the rejection. */
  reason: string;
}

// =============================================================================
// verify_claim primitive
// =============================================================================

/**
 * Construction options for {@link createClaimVerifier} and
 * {@link createEditApplier}. The `repoRoot` is the directory relative
 * paths in citations and diffs are resolved against.
 */
export interface FileAccessOptions {
  /**
   * Repository root used to resolve relative paths in citations and edits.
   * Absolute paths in the citation/diff are used as-is and ignore this
   * value.
   */
  repoRoot: string;
}

/**
 * Read the content at the cited location and return a
 * {@link ClaimVerification} record.
 *
 * Path-resolution policy:
 *
 *   - Absolute `citation.file` → used verbatim.
 *   - Relative `citation.file` → resolved against `repoRoot`.
 *
 * Line-range policy:
 *
 *   - No `line` → return the whole file's content.
 *   - `line` only → return that one line (without trailing `\n`).
 *   - `line` + `endLine` → return the inclusive range joined by `\n`.
 *
 * When the file cannot be read or the requested line range falls outside
 * the file's bounds, `content` is `null` and `error` carries a one-line
 * explanation. The orchestrator uses this signal to decide whether the
 * reviewer's citation is itself bogus (a frequent failure mode the
 * trust-but-verify discipline is built to catch).
 */
export async function verifyClaim(
  citation: FileCitation,
  options: FileAccessOptions,
): Promise<ClaimVerification> {
  const resolvedPath = resolveCitationPath(citation.file, options.repoRoot);
  let text: string;
  try {
    text = await readFile(resolvedPath, 'utf8');
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    return { citation, content: null, error: `failed to read ${citation.file}: ${message}` };
  }

  // Whole-file citation.
  if (citation.line === undefined) {
    return { citation, content: text };
  }

  const lines = splitLines(text);
  const start = citation.line;
  const end = citation.endLine ?? citation.line;

  if (start < 1 || end < start) {
    return {
      citation,
      content: null,
      error: `invalid line range ${start}-${end} for ${citation.file}`,
    };
  }
  if (start > lines.length) {
    return {
      citation,
      content: null,
      error: `${citation.file} has ${lines.length} line(s); line ${start} is out of range`,
    };
  }

  const clampedEnd = Math.min(end, lines.length);
  const slice = lines.slice(start - 1, clampedEnd).join('\n');
  return { citation, content: slice };
}

/**
 * Convenience factory returning a {@link verifyClaim} bound to a specific
 * `repoRoot`. Lets the orchestrator pass a `verify` callable around its
 * code paths without re-supplying the root each call.
 */
export function createClaimVerifier(
  options: FileAccessOptions,
): (citation: FileCitation) => Promise<ClaimVerification> {
  return citation => verifyClaim(citation, options);
}

// =============================================================================
// Unified-diff edit application
// =============================================================================

/**
 * Unified-diff-shaped edit the orchestrator submits to {@link applyEdit}.
 *
 * We do not require the textual unified-diff format on the wire — most
 * usefully, the orchestrator can carry the pre/post images as already-
 * split string arrays. The shape mirrors a unified-diff hunk:
 *
 *   - `file` — path (absolute or repo-root-relative) to the file the
 *     edit targets.
 *   - `startLine` — 1-based line number where the pre-image starts.
 *   - `preImage` — the lines the orchestrator expects to find at
 *     `startLine`. The applier checks these match the file's current
 *     content; if they do not, the edit is rejected with an
 *     {@link EditConflictError}.
 *   - `postImage` — the lines that replace `preImage`. May be empty (a
 *     pure deletion) or longer than `preImage` (an insertion).
 *
 * A multi-hunk edit is represented as multiple {@link UnifiedDiff}
 * objects applied in order; the applier processes them top-to-bottom
 * (highest `startLine` first) so earlier hunks do not shift later ones'
 * line numbers.
 */
export interface UnifiedDiff {
  file: string;
  startLine: number;
  preImage: string[];
  postImage: string[];
}

/**
 * Result of {@link applyEdit}. On success, `applied` is `true` and the
 * file's new content is in `newContent`. On a pre-image mismatch, the
 * applier throws {@link EditConflictError} — it does not return a soft
 * failure, because conflict handling must abort the iteration per the
 * IP-M9 contract.
 */
export interface EditResult {
  file: string;
  applied: true;
  newContent: string;
}

/**
 * Error thrown by {@link applyEdit} when the diff's pre-image does not
 * match the file's current content at the requested line range.
 *
 * The message mentions the file path and the mismatched line range so
 * the iteration's failure surface is immediately actionable (per IP-M9
 * verification test `test_edit_conflict_aborts_iteration_cleanly`).
 */
export class EditConflictError extends Error {
  /** Path of the file the edit targeted. */
  readonly file: string;
  /** First line of the mismatched range (1-based). */
  readonly startLine: number;
  /** Last line of the mismatched range (1-based, inclusive). */
  readonly endLine: number;
  /** What the diff's pre-image said the file should contain. */
  readonly expected: string[];
  /** What the file actually contained at the cited range. */
  readonly actual: string[];

  constructor(args: {
    file: string;
    startLine: number;
    endLine: number;
    expected: string[];
    actual: string[];
  }) {
    super(
      `edit conflict in ${args.file} at lines ${args.startLine}-${args.endLine}: ` +
        `pre-image does not match current file content`,
    );
    this.name = 'EditConflictError';
    this.file = args.file;
    this.startLine = args.startLine;
    this.endLine = args.endLine;
    this.expected = args.expected;
    this.actual = args.actual;
  }
}

/**
 * Apply a unified-diff edit to a file on disk.
 *
 * Algorithm (deliberately simple — no external diff library needed):
 *
 *   1. Resolve the target path against `repoRoot`.
 *   2. Read the file and split into lines (preserving the original line
 *      ending convention by tracking whether the file had a trailing
 *      newline).
 *   3. Slice out the lines at the diff's `startLine` for `preImage.length`
 *      lines and compare them against `preImage`. On any mismatch, throw
 *      {@link EditConflictError}.
 *   4. Splice in `postImage` and re-join with `\n`, preserving the
 *      trailing newline if the original file had one.
 *   5. Write the new content back to disk and return it on
 *      {@link EditResult.newContent} so callers can re-read it for the
 *      next iteration without an extra disk hit.
 *
 * Concurrency: this function is not atomic against concurrent writers.
 * Out-of-band modifications between the read and the write window will
 * be silently overwritten — but the use case (orchestrator-driven edits
 * within a single session) does not contend.
 */
export async function applyEdit(
  diff: UnifiedDiff,
  options: FileAccessOptions,
): Promise<EditResult> {
  const resolvedPath = resolveCitationPath(diff.file, options.repoRoot);
  const original = await readFile(resolvedPath, 'utf8');
  const hadTrailingNewline = original.endsWith('\n');
  const lines = splitLines(original);

  if (diff.startLine < 1) {
    throw new Error(`invalid edit for ${diff.file}: startLine ${diff.startLine} must be >= 1`);
  }

  const endLine = diff.startLine + diff.preImage.length - 1;
  // Allow startLine === lines.length + 1 only when the pre-image is empty
  // (pure insertion at the file end). Otherwise the pre-image runs past
  // the file's end and cannot possibly match.
  if (diff.preImage.length > 0 && endLine > lines.length) {
    const actual = lines.slice(diff.startLine - 1);
    throw new EditConflictError({
      file: diff.file,
      startLine: diff.startLine,
      endLine,
      expected: diff.preImage,
      actual,
    });
  }

  const actual = lines.slice(diff.startLine - 1, diff.startLine - 1 + diff.preImage.length);
  if (!arraysEqual(actual, diff.preImage)) {
    throw new EditConflictError({
      file: diff.file,
      startLine: diff.startLine,
      endLine,
      expected: diff.preImage,
      actual,
    });
  }

  const newLines = [
    ...lines.slice(0, diff.startLine - 1),
    ...diff.postImage,
    ...lines.slice(diff.startLine - 1 + diff.preImage.length),
  ];
  let newContent = newLines.join('\n');
  if (hadTrailingNewline && !newContent.endsWith('\n')) {
    newContent += '\n';
  }

  await writeFile(resolvedPath, newContent, 'utf8');
  return { file: diff.file, applied: true, newContent };
}

/**
 * Convenience factory returning an {@link applyEdit} bound to a specific
 * `repoRoot`. Symmetric with {@link createClaimVerifier}.
 */
export function createEditApplier(
  options: FileAccessOptions,
): (diff: UnifiedDiff) => Promise<EditResult> {
  return diff => applyEdit(diff, options);
}

// =============================================================================
// Internals
// =============================================================================

/**
 * Resolve a citation's `file` field. Absolute paths are used verbatim;
 * relative paths are joined to `repoRoot`.
 */
function resolveCitationPath(file: string, repoRoot: string): string {
  return isAbsolute(file) ? file : resolve(repoRoot, file);
}

/**
 * Split a file's text into lines without retaining trailing-newline-only
 * artifacts. `"a\nb\n"` → `["a", "b"]` (we track the trailing newline
 * separately when writing back). `"a\nb"` → `["a", "b"]`. `""` → `[]`.
 */
function splitLines(text: string): string[] {
  if (text === '') return [];
  const trimmed = text.endsWith('\n') ? text.slice(0, -1) : text;
  return trimmed.split('\n');
}

/** Cheap structural-equality check for line arrays. */
function arraysEqual(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}
