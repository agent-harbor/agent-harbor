/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What an `ah review` reviewer is told: the prompt composer.
 *
 * Ported from the retired Rust implementation in
 * `crates/ah-cli/src/review/machinery.rs` (`dynamic_prompt_context`,
 * `build_reviewer_prompt_with_context`, `review_project_instructions`,
 * `append_remote_patch_handoff_instructions` and their helpers). The prompt
 * TEXT is a contract with the reviewer agents and with every overlay an
 * operator has written against it, so it is reproduced byte for byte: a
 * paraphrase here would silently change what every reviewer in every repository
 * is asked to do. The one deliberate difference is documented on
 * {@link composeReviewerPrompt}: the shared harness's YAML front matter is
 * dropped, and the harness is trimmed, because the prompt now travels as a
 * session prompt and must never begin with `---`.
 *
 * Every asset resolves through `readAhLibAsset` / `ahLibCandidates`
 * (`./utils.ts`), i.e. the same overlay → base order the Rust `AhLib` loader
 * uses, so a partial overlay overrides only what it ships.
 */

import * as fs from 'fs';
import * as os from 'os';
import { ahLibAssetExists, ahLibPath, readAhLibAsset, renderSharedReviewHarness } from './utils.js';

// ---------------------------------------------------------------------------
// Error rendering shared by the review modules.
//
// The Rust gates rendered their failures with `format!("{err:#}")`: every
// `.context(...)` layer, outermost first, joined by ": ". Those strings are
// what a reviewer is shown in a nudge and what an operator greps a log for, so
// the TypeScript port builds the same chain explicitly rather than letting a
// stack of unrelated `Error` messages decide the shape.
// ---------------------------------------------------------------------------

/**
 * glibc's `strerror` wording for the errno values these modules can meet.
 *
 * Rust's `std::io::Error` displays an OS error as `"<strerror> (os error N)"`
 * (e.g. `No such file or directory (os error 2)`), whereas Node's messages are
 * libuv's (`ENOENT: no such file or directory, open '…'`). The table keeps the
 * reviewer-facing text identical to what the Rust gates printed for the common
 * cases; anything not listed falls back to Node's own message, which is still
 * accurate, just phrased differently.
 */
const STRERROR: Readonly<Record<string, string>> = {
  ENOENT: 'No such file or directory',
  EACCES: 'Permission denied',
  EPERM: 'Operation not permitted',
  EISDIR: 'Is a directory',
  ENOTDIR: 'Not a directory',
  EEXIST: 'File exists',
  ELOOP: 'Too many levels of symbolic links',
  ENAMETOOLONG: 'File name too long',
  ENOSPC: 'No space left on device',
  EROFS: 'Read-only file system',
  EMFILE: 'Too many open files',
};

/** The message of anything thrown, without assuming it is an `Error`. */
export function errorMessage(error: unknown): string {
  if (error instanceof Error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (typeof code === 'string' && Object.hasOwn(STRERROR, code)) {
      const errno = os.constants.errno[code as keyof typeof os.constants.errno];
      if (typeof errno === 'number') return `${STRERROR[code]} (os error ${errno})`;
    }
    return error.message;
  }
  return String(error);
}

/**
 * Run `body`, prefixing any failure with `context` the way anyhow's
 * `.with_context(...)` + `{:#}` rendering did (`"<context>: <cause>"`).
 */
export function withContext<T>(context: string, body: () => T): T {
  try {
    return body();
  } catch (error) {
    throw new Error(`${context}: ${errorMessage(error)}`, { cause: error });
  }
}

// ---------------------------------------------------------------------------
// The review subject and invocation options
// ---------------------------------------------------------------------------

/** What an `ah review` run reviews: a diff (`changes`) or the tracked tree (`codebase`). */
export type ReviewSubjectKind = 'changes' | 'codebase';

/**
 * The review target as the prompt describes it.
 *
 * `diff` is only meaningful for `changes`; a `codebase` review has none and its
 * prompt says so explicitly rather than showing an empty fence.
 */
export interface ReviewSubject {
  kind: ReviewSubjectKind;
  summary: string;
  fileList: string[];
  diff?: string | null;
}

/** The prompt's "Review Mode" line (`ReviewSubject::scope_label`). */
export function reviewScopeLabel(kind: ReviewSubjectKind): string {
  switch (kind) {
    case 'changes':
      return 'changed code';
    case 'codebase':
      return 'codebase';
    default:
      // Unreachable for well-typed callers; a value arriving from JSON or argv
      // is refused rather than rendered as a mode the reviewer cannot act on.
      throw new Error(`unknown review subject kind '${String(kind)}'`);
  }
}

/**
 * The invocation options the prompt reports back to the reviewer.
 *
 * `mergePolicy` is `'manual' | 'on-pass'` and `pushPolicy` is
 * `'never' | 'on-pass'` — the `--merge-policy` / `--push-policy` spellings.
 * They are typed as `string` because they arrive from argv; an unknown value
 * is rejected by {@link dynamicPromptContext} instead of being described to the
 * reviewer as a policy that does not exist.
 */
export interface ReviewPromptOptions {
  paths: string[];
  focus: string[];
  mergePolicy: string;
  pushPolicy: string;
}

/**
 * Byte budget for the "## Files" inventory. A codebase review of a large
 * repository would otherwise spend most of the prompt on a file listing the
 * reviewer can recover with search tools anyway.
 */
export const FILE_LIST_PROMPT_LIMIT = 20_000;

/**
 * Render a bulleted file inventory bounded by `byteLimit` UTF-8 bytes.
 *
 * Entries are kept whole: the first entry that would cross the budget stops
 * the listing, and a trailing line says how many were left out so the reviewer
 * knows the inventory is partial. Bytes (not UTF-16 code units) are counted, as
 * the Rust `String::len` did, so a non-ASCII path budgets the same.
 */
export function formatFileList(files: string[], byteLimit: number): string {
  if (files.length === 0) {
    return '(No files listed)\n';
  }

  let rendered = '';
  let renderedBytes = 0;
  let renderedCount = 0;
  for (const file of files) {
    const line = `- ${file}\n`;
    const lineBytes = Buffer.byteLength(line, 'utf8');
    if (renderedBytes + lineBytes > byteLimit) {
      break;
    }
    rendered += line;
    renderedBytes += lineBytes;
    renderedCount += 1;
  }

  if (renderedCount < files.length) {
    rendered +=
      `- ... ${files.length - renderedCount} additional file(s) omitted from prompt inventory; ` +
      'use repository search tools for the full list.\n';
  }

  return rendered;
}

/** The `--path` filter as one comma-separated line. */
export function formatPathFilter(paths: string[]): string {
  return paths.join(', ');
}

/** The merge-policy paragraph the reviewer is shown, per `--merge-policy`. */
function mergePolicyParagraph(mergePolicy: string): string {
  switch (mergePolicy) {
    case 'manual':
      return (
        'The coordinator will leave any successful review coordinator branch for the caller ' +
        'to merge after the run. Do not push changes yourself.\n'
      );
    case 'on-pass':
      return (
        'After every reviewer passes, the coordinator will automatically merge the ' +
        'successful review coordinator branch into the invoking branch when reviewers ' +
        'produce fixes. Clean reviews with no reviewer branches are a successful no-op. ' +
        'Keep fixes focused, committed, and ready for mechanical merge. Do not push ' +
        'changes yourself.\n'
      );
    default:
      throw new Error(`unknown review merge policy '${mergePolicy}' (expected manual or on-pass)`);
  }
}

/**
 * The per-invocation section of a reviewer prompt: what is being reviewed,
 * under which authorization, with which focus and completion policy, over
 * which files, and (for `changes`) the diff itself.
 *
 * Ported verbatim from the Rust `dynamic_prompt_context`.
 */
export function dynamicPromptContext(subject: ReviewSubject, options: ReviewPromptOptions): string {
  // Validated up front so an invalid policy fails before any text is built.
  const mergeParagraph = mergePolicyParagraph(options.mergePolicy);
  if (options.pushPolicy !== 'never' && options.pushPolicy !== 'on-pass') {
    throw new Error(
      `unknown review push policy '${options.pushPolicy}' (expected never or on-pass)`,
    );
  }

  let context = '';
  context += '# REVIEW INVOCATION CONTEXT\n\n';
  context += '## Review Mode\n';
  context += reviewScopeLabel(subject.kind);
  context += '\n';
  context += '\n';
  context += '## Target Summary\n';
  context += subject.summary;
  context += '\n';

  context += '\n';
  context += '## Review Authorization and Safety\n';
  context +=
    'This is an authorized defensive review of the local repository/workspace described above. ' +
    'Keep validation inside that workspace using unit tests, integration tests, mock services, ' +
    'fixtures, or local harnesses. Do not attempt or provide operational steps for unauthorized ' +
    'access, credential theft, persistence, evasion, or activity against third-party systems.\n';

  if (options.paths.length > 0) {
    context += '\n';
    context += '## Path Filter\n';
    context += formatPathFilter(options.paths);
    context += '\n';
    context +=
      '\nTreat the path filter as the authoritative review target. Keep findings, ' +
      'fixes, and report entries inside these paths unless a file outside the ' +
      'filter is a direct caller, callee, test, generated contract, or ' +
      'configuration boundary needed to prove or fix a scoped issue. Do not ' +
      'expand into unrelated subsystems just because they match a generic ' +
      'checklist item.\n';
  }

  if (options.focus.length > 0) {
    context += '\n';
    context += '## Free-Form Review Focus\n';
    for (const item of options.focus) {
      context += '- ';
      context += item;
      context += '\n';
    }
  }

  context += '\n';
  context += '## Completion Policy\n';
  context += '- Merge policy: ';
  context += options.mergePolicy;
  context += '\n';
  context += '- Push policy: ';
  context += options.pushPolicy;
  context += '\n';
  context += mergeParagraph;
  if (options.pushPolicy === 'on-pass') {
    context +=
      'After the automatic merge lands a coordinator branch, or after a no-branch remote ' +
      'patch handoff advances the invoking branch, the coordinator will push the invoking ' +
      'branch. Clean reviews with no new commits do not push. Reviewer commits therefore ' +
      'must not contain secrets, machine-local paths, or unrelated work.\n';
  }

  context += '\n';
  context += '## Files\n';
  context += formatFileList(subject.fileList, FILE_LIST_PROMPT_LIMIT);
  context += '\n';

  if (subject.kind === 'changes') {
    context += '\n';
    context += '## Changed-Code Review Instructions\n';
    context +=
      'A diff is provided as the starting point. Do not limit validation to ' +
      'visible changed lines when adjacent code, tests, configuration, or data ' +
      'flow is needed to confirm or rule out an issue.\n\n';
    context += '## Diff Content\n';
    // `null`/`undefined` mean "no diff was captured": the heading stays and no
    // fence is emitted, exactly as the Rust `Option::None` arm did.
    if (subject.diff !== undefined && subject.diff !== null) {
      context += '```diff\n';
      context += subject.diff;
      if (!subject.diff.endsWith('\n')) {
        context += '\n';
      }
      context += '```\n';
    }
  } else {
    context += '\n';
    context += '## Codebase Review Instructions\n';
    context +=
      'No diff is provided. Use repository navigation, search, tests, and ' +
      'static/dynamic analysis tools to inspect the requested scope. Start ' +
      'from the focus instructions and tracked file inventory, then expand ' +
      'to adjacent code needed to validate the relevant model and behavior.\n';
  }

  return context;
}

// ---------------------------------------------------------------------------
// Reviewer names → role prompts
// ---------------------------------------------------------------------------

/**
 * Built-in reviewer name → the `review-agents/<name>.md` role prompts it is
 * composed from, in order. The focused security reviewers layer the base
 * `Security-Reviewer` prompt under their specialist pass, so a specialist
 * never loses the shared security rules.
 *
 * A `Map` rather than an object literal so a name like `constructor` or
 * `__proto__` can never resolve to something inherited.
 */
const REVIEWER_PROMPTS: ReadonlyMap<string, readonly string[]> = new Map([
  ['goal-adherence', ['Goal-Adherence-Reviewer']],
  ['test-integrity', ['Test-Integrity-Reviewer']],
  ['security', ['Security-Reviewer']],
  ['security-access-control', ['Security-Reviewer', 'Security-Access-Control-Reviewer']],
  ['security-auth', ['Security-Reviewer', 'Security-Auth-Reviewer']],
  [
    'security-execution-boundaries',
    ['Security-Reviewer', 'Security-Execution-Boundaries-Reviewer'],
  ],
  ['security-injection', ['Security-Reviewer', 'Security-Injection-Reviewer']],
  ['security-secrets', ['Security-Reviewer', 'Security-Secrets-Reviewer']],
  ['security-lifecycle', ['Security-Reviewer', 'Security-Lifecycle-Reviewer']],
  ['dependency-hygiene', ['Dependency-Hygiene-Reviewer']],
  ['architecture', ['Architecture-Layering-Reviewer']],
  ['duplication', ['Duplication-DRY-Reviewer']],
  ['performance', ['Performance-Reviewer']],
  ['concurrency', ['Concurrency-Reviewer']],
  ['idioms', ['Idioms-Conventions-Reviewer']],
  ['compatibility', ['Compatibility-Policy-Reviewer']],
  ['corner-cases', ['Corner-Cases-Reviewer']],
  ['accessibility', ['Accessibility-Reviewer']],
]);

/**
 * The role prompts a built-in reviewer is composed from, or `undefined` for a
 * name that is not a built-in reviewer.
 *
 * `security-suite` is deliberately absent: it is a SELECTOR that expands into
 * the focused security reviewers, not a reviewer with a prompt of its own.
 * Returns a fresh array, so a caller cannot mutate the table.
 */
export function reviewerPromptNames(reviewer: string): string[] | undefined {
  const names = REVIEWER_PROMPTS.get(reviewer);
  return names === undefined ? undefined : [...names];
}

/**
 * Every reviewer name `--reviewers` accepts, in the order the "unknown
 * reviewer" error lists them (including the `security-suite` selector).
 */
export function allReviewerNames(): string[] {
  return [
    'goal-adherence',
    'test-integrity',
    'security',
    'security-suite',
    'security-access-control',
    'security-auth',
    'security-execution-boundaries',
    'security-injection',
    'security-secrets',
    'security-lifecycle',
    'dependency-hygiene',
    'architecture',
    'duplication',
    'performance',
    'concurrency',
    'idioms',
    'compatibility',
    'corner-cases',
    'accessibility',
  ];
}

/**
 * The project's own review instructions, as a prompt section, or `undefined`.
 *
 * Read from the optional `review-agents/fragments/Project-Instructions.md`
 * asset, which a repository may ship in an overlay (`.ah/ah-lib-overlay/`) —
 * built-in prompts stay project-agnostic and project conventions live there.
 * That overlay is used only when the person names it (`--ah-lib-overlay`).
 * An absent fragment and a blank one both mean "no section"; a fragment that
 * exists but cannot be read is an error, because silently reviewing without
 * the project's rules is worse than not reviewing.
 */
export function reviewProjectInstructions(): string | undefined {
  const segments = ['review-agents', 'fragments', 'Project-Instructions.md'];
  if (!ahLibAssetExists(...segments)) {
    return undefined;
  }
  const content = withContext(
    'failed to load review project instructions fragment from ah-lib',
    () => fs.readFileSync(ahLibPath(...segments), 'utf8'),
  );
  const trimmed = content.trim();
  if (trimmed.length === 0) {
    return undefined;
  }
  return `# PROJECT-SPECIFIC REVIEW INSTRUCTIONS\n\n${trimmed}`;
}

// ---------------------------------------------------------------------------
// Composition
// ---------------------------------------------------------------------------

/** Inputs to {@link composeReviewerPrompt}. */
export interface ComposeReviewerPromptOptions {
  /** A built-in reviewer name (see {@link allReviewerNames}). */
  reviewer: string;
  /**
   * The report path AS THE REVIEWER SEES IT — workspace-relative for a reviewer
   * running in a prepared workspace or remote VM, where the coordinator's
   * absolute path would not exist.
   */
  outputFileForPrompt: string;
  /** {@link dynamicPromptContext}'s output for this run. */
  dynamicContext: string;
  /** {@link reviewProjectInstructions}'s output, when there is one. */
  projectContext?: string;
}

/**
 * A reviewer's full prompt: the shared harness (rendered for the report path),
 * the invocation context, the project's instructions when present, then the
 * reviewer's role prompt(s), joined by blank lines.
 *
 * Throws for a name that is not a built-in reviewer, naming every valid one.
 *
 * Two deliberate differences from the Rust composer, both in the harness part
 * and both via the shared `renderSharedReviewHarness` (`./utils.ts`) that the
 * milestone review round also uses, so the two read one contract: the
 * harness's YAML front matter is dropped and the harness is trimmed. The prompt
 * now reaches the agent as a SESSION prompt rather than through a prompt file,
 * and a prompt whose first line is `---` reads as a `--` flag to every agent
 * launcher that receives it positionally; `title:`/`status:` were never
 * instructions to the reviewer anyway.
 *
 * This is the reviewer's TASK turn, not its system prompt. The reviewer is
 * spawned through the SDK with role `reviewer`, and the server's task executor
 * assembles its system text — the base prompt, the `reviewer` role prompt and
 * the prompt fragments of the session's enabled Extensions — through the one
 * assembly function every launch path shares (`crates/ah-prompt-assembly`;
 * `specs/Enabled-Practices.md` § "Prompt assembly"). Nothing here may repeat
 * that text: it would put configuration-derived instructions into the
 * per-review turn, where they defeat the reusable system prefix.
 */
export function composeReviewerPrompt(options: ComposeReviewerPromptOptions): string {
  // The harness is loaded first, as the Rust caller did, so a missing harness is
  // reported as such even when the reviewer name is also wrong.
  const harness = withContext('failed to load shared review harness from ah-lib', () =>
    renderSharedReviewHarness(options.outputFileForPrompt),
  );
  const promptNames = reviewerPromptNames(options.reviewer);
  if (promptNames === undefined) {
    throw new Error(
      `unknown built-in reviewer '${options.reviewer}'. Use --reviewers with one of: ` +
        allReviewerNames().join(', '),
    );
  }
  const rolePrompts = promptNames.map(promptName =>
    withContext(`failed to load reviewer prompt '${promptName}'`, () =>
      readAhLibAsset('review-agents', `${promptName}.md`),
    ),
  );

  const parts = [harness, options.dynamicContext];
  if (options.projectContext !== undefined) {
    parts.push(options.projectContext);
  }
  parts.push(...rolePrompts);
  return parts.join('\n\n');
}

/**
 * `prompt` followed by the remote (VM/devcontainer) patch-handoff section.
 *
 * A remote reviewer's commits live in a workspace the coordinator cannot reach,
 * so the only way its fix comes home is a `git format-patch` bundle written to
 * `patchFileForPrompt` against `baseCommit`. The section says so, and guards
 * the two ways that handoff has gone wrong: sweeping inherited dirty files into
 * the fix, and a metadata-only nudge replacing a real patch with an empty one.
 */
export function appendRemotePatchHandoffInstructions(
  prompt: string,
  baseCommit: string,
  patchFileForPrompt: string,
): string {
  return (
    prompt +
    '\n\n## Remote Reviewer Patch Handoff\n' +
    'This review is running in a VM/devcontainer workspace. The coordinator can only merge ' +
    'your fix if it receives a git patch bundle from that remote workspace.\n' +
    '- Treat any dirty files that existed when the remote workspace started as baseline context. ' +
    'Do not sweep inherited dirty changes into your fix commit with `git add -A` or broad path staging; ' +
    'stage only hunks you intentionally changed for this review.\n' +
    '- After you create a fix commit and before writing the JSON report, run:\n' +
    `\`git format-patch --stdout ${baseCommit}..HEAD > ${patchFileForPrompt}\`\n` +
    '- Use that exact base commit and output path.\n' +
    '- For every security fix, `fixes_applied[].verification` must cite the exact ' +
    'automated regression test or concrete `just ...` command you ran. ' +
    'Do not rely on phrases like "verified manually" or "tests pass" without ' +
    'naming the automated command.\n' +
    '- When a follow-up prompt asks you to correct only report metadata, preserve ' +
    'any real committed fix and non-empty patch handoff; do not replace it with ' +
    'an empty patch or a clean-pass/fail report unless you have disproven the fix.\n' +
    '- If you made no changes and `fixes_applied` is empty, no patch file is required.\n' +
    '- If the patch command fails, report a blocking infrastructure issue instead of ' +
    'claiming the fix was applied.\n'
  );
}
