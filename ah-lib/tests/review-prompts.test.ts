/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah review`'s prompt composer (`ah-lib/loops/review-prompts.ts`).
 *
 * These cells are the Rust unit tests that pinned the composer in
 * `crates/ah-cli/src/review/machinery.rs`, moved here with it; each names the
 * Rust test it replaces. The Rust cells built prompts from `AhLib::embedded()`,
 * i.e. the shipped `ah-lib/` tree and nothing else. The TypeScript resolution
 * (`ahLibCandidates`) also consults `process.cwd()` — including this
 * repository's own `.ah/ah-lib-overlay/`, which ships a real
 * `Project-Instructions.md` — so every cell runs from a fresh temporary
 * directory with `AH_LIB_DIR` pointed at the checkout's `ah-lib/` and
 * `AH_LIB_OVERLAY_DIR` cleared, which is the same isolation `embedded()` gave.
 * Overlay cells then opt in to exactly the overlay they are about.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  FILE_LIST_PROMPT_LIMIT,
  allReviewerNames,
  appendRemotePatchHandoffInstructions,
  composeReviewerPrompt,
  dynamicPromptContext,
  formatFileList,
  formatPathFilter,
  reviewProjectInstructions,
  reviewScopeLabel,
  reviewerPromptNames,
  type ReviewPromptOptions,
  type ReviewSubject,
} from '../loops/review-prompts.js';
import { renderReviewHarness, renderSharedReviewHarness } from '../loops/utils.js';

const AH_LIB = path.resolve(__dirname, '..');
const REPO_ROOT = path.resolve(AH_LIB, '..');

/** What `--security-suite` expands to (selection itself stays in Rust). */
const SECURITY_SUITE = [
  'security-access-control',
  'security-auth',
  'security-execution-boundaries',
  'security-injection',
  'security-lifecycle',
  'security-secrets',
];

/** `common_args()`: manual merge, never push, no paths, no focus. */
function commonOptions(overrides: Partial<ReviewPromptOptions> = {}): ReviewPromptOptions {
  return { paths: [], focus: [], mergePolicy: 'manual', pushPolicy: 'never', ...overrides };
}

function codebaseSubject(summary: string, fileList: string[]): ReviewSubject {
  return { kind: 'codebase', summary, fileList, diff: null };
}

/**
 * One reviewer's prompt, composed the way `build_reviewer_prompt` did:
 * invocation context, project instructions, then the harness and role join.
 */
function buildPrompt(
  reviewer: string,
  subject: ReviewSubject,
  options: ReviewPromptOptions,
  outputFileForPrompt = `/tmp/ah-review-${reviewer}.json`,
): string {
  return composeReviewerPrompt({
    reviewer,
    outputFileForPrompt,
    dynamicContext: dynamicPromptContext(subject, options),
    projectContext: reviewProjectInstructions(),
  });
}

let savedCwd: string;
let savedEnv: { AH_LIB_DIR?: string; AH_LIB_OVERLAY_DIR?: string };
let scratch: string;

beforeEach(() => {
  savedCwd = process.cwd();
  savedEnv = {
    AH_LIB_DIR: process.env.AH_LIB_DIR,
    AH_LIB_OVERLAY_DIR: process.env.AH_LIB_OVERLAY_DIR,
  };
  scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'review-prompts-'));
  process.chdir(scratch);
  process.env.AH_LIB_DIR = AH_LIB;
  delete process.env.AH_LIB_OVERLAY_DIR;
});

afterEach(() => {
  process.chdir(savedCwd);
  if (savedEnv.AH_LIB_DIR === undefined) delete process.env.AH_LIB_DIR;
  else process.env.AH_LIB_DIR = savedEnv.AH_LIB_DIR;
  if (savedEnv.AH_LIB_OVERLAY_DIR === undefined) delete process.env.AH_LIB_OVERLAY_DIR;
  else process.env.AH_LIB_OVERLAY_DIR = savedEnv.AH_LIB_OVERLAY_DIR;
  fs.rmSync(scratch, { recursive: true, force: true });
});

describe('dynamic prompt context and composition', () => {
  it('codebase security prompt contains the focus and no diff', () => {
    // Replaces Rust `codebase_security_prompt_contains_focus_without_diff`.
    const prompt = buildPrompt(
      'security',
      codebaseSubject('Codebase review over all tracked files\nTracked files: 2', [
        'services/api/src/lib.rs',
        'services/auth/src/lib.rs',
      ]),
      commonOptions({ focus: ['Review authorization-sensitive API boundaries'] }),
    );

    expect(prompt).toContain('Codebase Review Instructions');
    expect(prompt).toContain('## Review Authorization and Safety');
    expect(prompt).toContain('authorized defensive review of the local repository/workspace');
    expect(prompt).toContain('mock services, fixtures, or local harnesses');
    expect(prompt).toContain('Review authorization-sensitive API boundaries');
    expect(prompt).toContain('## Completion Policy');
    expect(prompt).toContain('- Merge policy: manual');
    expect(prompt).toContain('- Push policy: never');
    expect(prompt).toContain('Detector');
    expect(prompt).not.toContain('```diff');
  });

  it('describes the auto merge and push policy', () => {
    // Replaces Rust `prompt_describes_auto_merge_and_push_policy`.
    const prompt = buildPrompt(
      'security',
      codebaseSubject('Codebase review over all tracked files\nTracked files: 1', ['src/lib.rs']),
      commonOptions({ mergePolicy: 'on-pass', pushPolicy: 'on-pass' }),
    );

    expect(prompt).toContain('- Merge policy: on-pass');
    expect(prompt).toContain('- Push policy: on-pass');
    expect(prompt).toContain('automatically merge the');
    expect(prompt).toContain('coordinator will push the invoking branch');
    expect(prompt).toContain('no-branch remote');
    expect(prompt).toContain('Clean reviews with no new commits do not push');
    expect(prompt).toContain('Do not push changes yourself');
  });

  it('rejects a merge or push policy that does not exist', () => {
    // No Rust counterpart: the Rust policies were enums, so an unknown value
    // could not reach the prompt. Argv strings can.
    const subject = codebaseSubject('s', []);
    expect(() => dynamicPromptContext(subject, commonOptions({ mergePolicy: 'always' }))).toThrow(
      "unknown review merge policy 'always'",
    );
    expect(() => dynamicPromptContext(subject, commonOptions({ pushPolicy: 'always' }))).toThrow(
      "unknown review push policy 'always'",
    );
  });

  it('embedded review prompts do not advertise hard timeouts', () => {
    // Replaces Rust `embedded_review_prompts_do_not_advertise_hard_timeouts`.
    const subject = codebaseSubject('Codebase review over all tracked files\nTracked files: 1', [
      'src/lib.rs',
    ]);
    expect(SECURITY_SUITE.length).toBeGreaterThan(1);
    for (const reviewer of SECURITY_SUITE) {
      const prompt = buildPrompt(reviewer, subject, commonOptions());
      expect(prompt, reviewer).not.toContain('timeout = "');
      expect(prompt, reviewer).not.toContain('review_timeout');
    }
  });

  it('embedded review prompts reject indefinite monitor commands', () => {
    // Replaces Rust `embedded_review_prompts_reject_indefinite_monitor_commands`.
    const subject = codebaseSubject('Codebase review over all tracked files\nTracked files: 1', [
      'src/lib.rs',
    ]);
    for (const reviewer of SECURITY_SUITE) {
      const prompt = buildPrompt(reviewer, subject, commonOptions());
      expect(prompt, reviewer).toContain('Tool commands must be finite');
      expect(prompt, reviewer).toContain('`tail -f`');
      expect(prompt, reviewer).toContain('terminate any');
      expect(prompt, reviewer).toContain('background monitor children');
    }
  });

  it('path-scoped codebase prompt tells reviewers not to drift', () => {
    // Replaces Rust `path_scoped_codebase_prompt_tells_reviewers_not_to_drift`.
    const prompt = buildPrompt(
      'security',
      codebaseSubject('Codebase review over services/api\nTracked files: 1', [
        'services/api/src/lib.rs',
      ]),
      commonOptions({ paths: ['services/api'] }),
    );

    expect(prompt).toContain('## Path Filter');
    expect(prompt).toContain('services/api');
    expect(prompt).toContain('Treat the path filter as the authoritative review target');
    expect(prompt).toContain('Do not expand into unrelated subsystems');
    // Built-in review prompts must stay project-agnostic.
    expect(prompt).not.toContain('test-rust-package');
    expect(prompt).not.toContain('test-rust-single');
  });

  it('renders a changed-code review with its diff fenced', () => {
    // No single Rust counterpart: pins the `changes` arm of
    // `dynamic_prompt_context`, including the newline it adds before the fence.
    const context = dynamicPromptContext(
      { kind: 'changes', summary: 'Git changes review', fileList: ['a.rs'], diff: '+x' },
      commonOptions(),
    );
    expect(context).toContain('## Review Mode\nchanged code\n');
    expect(context).toContain('## Changed-Code Review Instructions\n');
    expect(context.endsWith('## Diff Content\n```diff\n+x\n```\n')).toBe(true);

    const noDiff = dynamicPromptContext(
      { kind: 'changes', summary: 's', fileList: [], diff: null },
      commonOptions(),
    );
    expect(noDiff.endsWith('## Diff Content\n')).toBe(true);
    expect(noDiff).toContain('## Files\n(No files listed)\n');
  });

  it('labels the review scope as the Rust scope_label did', () => {
    expect(reviewScopeLabel('changes')).toBe('changed code');
    expect(reviewScopeLabel('codebase')).toBe('codebase');
  });
});

describe('project instructions and overlays', () => {
  const subject = codebaseSubject('Codebase review over services/api\nTracked files: 1', [
    'services/api/src/lib.rs',
  ]);

  it('includes the project fragment from an ah-lib overlay', () => {
    // Replaces Rust `codebase_prompt_includes_project_fragment_from_ah_lib_overlay`.
    const overlay = path.join(scratch, 'overlay');
    fs.mkdirSync(path.join(overlay, 'review-agents', 'fragments'), { recursive: true });
    fs.writeFileSync(
      path.join(overlay, 'review-agents', 'fragments', 'Project-Instructions.md'),
      'Use `project-test --case scoped-auth` for focused verification.',
    );
    process.env.AH_LIB_OVERLAY_DIR = overlay;

    const prompt = buildPrompt('security', subject, commonOptions({ paths: ['services/api'] }));
    expect(prompt).toContain('# PROJECT-SPECIFIC REVIEW INSTRUCTIONS');
    expect(prompt).toContain('Use `project-test --case scoped-auth`');
  });

  it('uses a configured partial overlay with fallback, ahead of the repo-local one', () => {
    // Replaces Rust `codebase_prompt_uses_project_configured_partial_overlay_with_fallback`.
    // The configured overlay is `AH_LIB_OVERLAY_DIR` (what `ah exec` exports
    // from `--ah-lib-overlay`), and the repo-local decoy is found through cwd.
    const configured = path.join(scratch, 'configured-ah-lib-overlay');
    fs.mkdirSync(path.join(configured, 'review-agents'), { recursive: true });
    fs.writeFileSync(
      path.join(configured, 'review-agents', 'Security-Reviewer.md'),
      '# PROJECT-CONFIGURED SECURITY REVIEWER OVERRIDE',
    );
    const conventional = path.join(scratch, '.ah', 'ah-lib-overlay', 'review-agents');
    fs.mkdirSync(conventional, { recursive: true });
    fs.writeFileSync(
      path.join(conventional, 'Security-Reviewer.md'),
      '# REPO-LOCAL SECURITY REVIEWER DECOY',
    );
    process.env.AH_LIB_OVERLAY_DIR = configured;

    const prompt = buildPrompt('security', subject, commonOptions({ paths: ['services/api'] }));
    expect(prompt).toContain('# PROJECT-CONFIGURED SECURITY REVIEWER OVERRIDE');
    expect(prompt).not.toContain('# REPO-LOCAL SECURITY REVIEWER DECOY');
    // The overlay ships no harness, so it falls back to the built-in one.
    expect(prompt).toContain('Defensive security work only');
  });

  it('uses the repo-local ah-lib overlay by convention', () => {
    // Replaces Rust `codebase_prompt_uses_repo_local_ah_lib_overlay_by_convention`.
    const overlay = path.join(scratch, '.ah', 'ah-lib-overlay');
    fs.mkdirSync(path.join(overlay, 'review-agents', 'fragments'), { recursive: true });
    fs.writeFileSync(
      path.join(overlay, 'review-agents', 'fragments', 'Project-Instructions.md'),
      'Repo-local reviewers must run `just test-rust-single focused_case`.',
    );

    const prompt = buildPrompt('security', subject, commonOptions({ paths: ['services/api'] }));
    expect(prompt).toContain('# PROJECT-SPECIFIC REVIEW INSTRUCTIONS');
    expect(prompt).toContain('Repo-local reviewers must run `just test-rust-single');
  });

  it('treats an absent or blank fragment as no section, and trims a present one', () => {
    // No single Rust counterpart: pins `review_project_instructions`' three arms.
    expect(reviewProjectInstructions()).toBeUndefined();

    const overlay = path.join(scratch, 'overlay');
    const fragment = path.join(overlay, 'review-agents', 'fragments', 'Project-Instructions.md');
    fs.mkdirSync(path.dirname(fragment), { recursive: true });
    process.env.AH_LIB_OVERLAY_DIR = overlay;

    fs.writeFileSync(fragment, '  \n\t\n');
    expect(reviewProjectInstructions()).toBeUndefined();

    fs.writeFileSync(fragment, '\n  Run the focused target.  \n');
    expect(reviewProjectInstructions()).toBe(
      '# PROJECT-SPECIFIC REVIEW INSTRUCTIONS\n\nRun the focused target.',
    );
  });

  it("keeps Agent Harbor's own project fragment on the just verification targets", () => {
    // Replaces Rust `agent_harbor_project_fragment_requires_just_verification_targets`.
    const fragment = fs.readFileSync(
      path.join(
        REPO_ROOT,
        '.ah',
        'ah-lib-overlay',
        'review-agents',
        'fragments',
        'Project-Instructions.md',
      ),
      'utf8',
    );

    expect(fragment).toContain('Do not start a nested devshell');
    expect(fragment).toContain('do not run `nix develop`');
    expect(fragment).toContain('raw `cargo test`');
    expect(
      fragment.includes("Use the repository's\n  `just` targets") ||
        fragment.includes("Use the repository's `just` targets"),
    ).toBe(true);
    expect(fragment).toContain('test-rust-package-focused');
    expect(fragment).toContain('do not spawn Agent Harbor helper binaries');
    expect(fragment).toContain('Use `just test-rust-package <crate> ...`');
    expect(fragment).toContain('prebuilt helper binaries');
  });
});

describe('reviewer names and role prompts', () => {
  it('composes each focused security reviewer from the base and its specialist prompt', () => {
    // Replaces the prompt-name half of Rust `security_suite_expands_to_focused_reviewers`
    // (which reviewers `--security-suite` selects is still decided in Rust).
    const specialists: Record<string, string> = {
      'security-access-control': 'Security-Access-Control-Reviewer',
      'security-auth': 'Security-Auth-Reviewer',
      'security-execution-boundaries': 'Security-Execution-Boundaries-Reviewer',
      'security-injection': 'Security-Injection-Reviewer',
      'security-lifecycle': 'Security-Lifecycle-Reviewer',
      'security-secrets': 'Security-Secrets-Reviewer',
    };
    for (const reviewer of SECURITY_SUITE) {
      expect(reviewerPromptNames(reviewer)).toEqual(['Security-Reviewer', specialists[reviewer]]);
      expect(allReviewerNames()).toContain(reviewer);
    }
    // The suite is a selector, not a reviewer with a prompt of its own.
    expect(allReviewerNames()).toContain('security-suite');
    expect(reviewerPromptNames('security-suite')).toBeUndefined();
    // Inherited object keys must never resolve to a reviewer.
    expect(reviewerPromptNames('constructor')).toBeUndefined();
  });

  it('every listed reviewer except the suite selector has role prompts that exist', () => {
    // No single Rust counterpart: keeps the name table and the shipped assets
    // from drifting apart.
    for (const reviewer of allReviewerNames()) {
      if (reviewer === 'security-suite') continue;
      const names = reviewerPromptNames(reviewer);
      expect(names, reviewer).toBeDefined();
      for (const name of names ?? []) {
        expect(fs.existsSync(path.join(AH_LIB, 'review-agents', `${name}.md`)), name).toBe(true);
      }
    }
  });

  it('layers the base and specialist prompts for a focused security reviewer', () => {
    // Replaces Rust `focused_security_prompt_layers_base_and_specialist_prompts`.
    const prompt = buildPrompt(
      'security-access-control',
      codebaseSubject('Codebase review over all tracked files\nTracked files: 1', [
        'services/api/src/lib.rs',
      ]),
      commonOptions(),
      '/tmp/security-access-control.json',
    );

    expect(prompt).toContain('TOPIC: SECURITY REVIEW');
    expect(prompt).toContain('SPECIALIST PASS: AUTHORIZATION, ACCESS CONTROL, AND IDOR');
    expect(prompt).toContain('/tmp/security-access-control.json');
    expect(prompt).toContain('REQUIRED OUTPUT SCHEMA (STRICT JSON)');
    expect(prompt).toContain('Do not include comments, trailing commas');
    expect(prompt).not.toContain('// Critical verification failures');
  });

  it('can name a workspace-relative report path', () => {
    // Replaces Rust `prepared_reviewer_prompt_can_use_workspace_relative_report_path`.
    const prompt = buildPrompt(
      'security-auth',
      codebaseSubject('Codebase review over all tracked files\nTracked files: 1', [
        'services/api/src/lib.rs',
      ]),
      commonOptions(),
      'target/ah-review/run-123/ah-review-security-auth.json',
    );

    expect(prompt).toContain('target/ah-review/run-123/ah-review-security-auth.json');
    expect(prompt).not.toContain(
      '/workspace/repo/target/ah-review/run-123/ah-review-security-auth.json',
    );
    expect(prompt).not.toContain('${output_file}');
  });

  it('refuses an unknown reviewer with the Rust message', () => {
    // No single Rust counterpart: pins the error text of
    // `build_reviewer_prompt_with_context`.
    expect(() =>
      composeReviewerPrompt({
        reviewer: 'nope',
        outputFileForPrompt: 'r.json',
        dynamicContext: '',
      }),
    ).toThrow(
      `unknown built-in reviewer 'nope'. Use --reviewers with one of: ${allReviewerNames().join(', ')}`,
    );
  });

  it('starts with the harness body (no front matter) and joins parts with blank lines', () => {
    // No Rust counterpart: the composed prompt now travels as a session
    // prompt, so it must never open with `---`, and the harness must be the
    // one the milestone round renders.
    const harness = renderSharedReviewHarness('out/r.json');
    const prompt = composeReviewerPrompt({
      reviewer: 'idioms',
      outputFileForPrompt: 'out/r.json',
      dynamicContext: 'CONTEXT',
      projectContext: 'PROJECT',
    });
    const role = fs.readFileSync(
      path.join(AH_LIB, 'review-agents', 'Idioms-Conventions-Reviewer.md'),
      'utf8',
    );

    expect(prompt.startsWith('-')).toBe(false);
    expect(prompt).toBe(`${harness}\n\nCONTEXT\n\nPROJECT\n\n${role}`);
    expect(renderReviewHarness('out/r.json', 'ROLE')).toBe(`${harness}\n\nROLE`);
  });

  it('substitutes the report path literally, as the Rust replace did', () => {
    // No Rust counterpart: a path that looks like a template or a regex
    // replacement pattern must come through byte for byte.
    const tricky = 'weird/$&/{{output_file}}/${output_file}.json';
    const harness = renderSharedReviewHarness(tricky);
    expect(harness).toContain(`\`${tricky}\``);
  });
});

describe('formatting helpers', () => {
  it('truncates large inventories', () => {
    // Replaces Rust `format_file_list_truncates_large_inventories`.
    const rendered = formatFileList(['a/very/long/path/one.rs', 'a/very/long/path/two.rs'], 28);
    expect(rendered).toContain('one.rs');
    expect(rendered).toContain('additional file');
    expect(rendered).toBe(
      '- a/very/long/path/one.rs\n' +
        '- ... 1 additional file(s) omitted from prompt inventory; use repository search tools for the full list.\n',
    );
  });

  it('counts the inventory budget in UTF-8 bytes', () => {
    // No Rust counterpart: Rust's `String::len` is bytes, JS `length` is not.
    // `- é\n` is 5 bytes but 4 UTF-16 units.
    expect(formatFileList(['é'], 4)).toContain('1 additional file(s) omitted');
    expect(formatFileList(['é'], 5)).toBe('- é\n');
    expect(formatFileList([], FILE_LIST_PROMPT_LIMIT)).toBe('(No files listed)\n');
  });

  it('joins the path filter with commas', () => {
    expect(formatPathFilter(['a', 'b/c'])).toBe('a, b/c');
    expect(formatPathFilter([])).toBe('');
  });

  it('requires an exact automated security test command in the remote patch handoff', () => {
    // Replaces Rust `remote_patch_handoff_prompt_requires_exact_security_test_command`.
    const prompt = appendRemotePatchHandoffInstructions(
      '',
      'abc123',
      'target/ah-review/security.patch',
    );

    expect(prompt).toContain('fixes_applied[].verification');
    expect(prompt).toContain('exact automated regression test');
    expect(prompt).toContain('concrete `just ...` command');
    expect(prompt).toContain('do not replace it with');
    expect(prompt).toContain('empty patch');
    expect(prompt).toContain(
      '`git format-patch --stdout abc123..HEAD > target/ah-review/security.patch`\n',
    );
    expect(prompt.startsWith('\n\n## Remote Reviewer Patch Handoff\n')).toBe(true);
  });
});
