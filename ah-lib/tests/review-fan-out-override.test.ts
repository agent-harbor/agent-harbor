/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * A project can change how `ah review` fans out, not only what its reviewers
 * are told.
 *
 * That is the property M2 of
 * `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
 * exists to deliver. Before it, a project could override every reviewer
 * prompt through `.ah/ah-lib-overlay/review-agents/` and nothing else: the
 * fan-out — how many reviewers run at once, in what layout, who settles a
 * conflict between them — was a Rust loop body no project could reach.
 *
 * ## Why this cannot pass while only prompts are overridable
 *
 * The run is driven the way the workflow engine drives it: the router's own
 * directive (`reviewRouterDirective`, which `workflows/review.ts` prints) is
 * computed from the invocation the dispatcher hands over — which names the
 * project loop with `--project-loop` when the operator's overlay carries one
 * (`crates/ah-cli/src/review/dispatch.rs`, `project_review_loop`) — and the
 * loop it names is run with exactly the arguments it names. Three overlays are
 * compared on the SAME invocation — two reviewers, `--working-copy worktree`,
 * `--loop smart`:
 *
 * - none: the shipped loop runs both reviewers at once (the observed peak of
 *   concurrent reviewer launches is 2) and settles conflicts with `smart`;
 * - prompts only (`review-agents/…`): identical, because a prompt is all such
 *   an overlay can change;
 * - a project loop (`loops/review-fan-out.mjs`): one reviewer at a time (peak
 *   1, launches strictly sequential, each streamed to the terminal) and
 *   conflicts handed to a human (`--loop rigid` on the merge).
 *
 * A loop entry that ignored the project loop would run the shipped loop and
 * observe peak 2 and `smart`; a loop body that did not consult the policy the
 * project passed would do the same. Only a fan-out a project can replace
 * passes.
 *
 * The router itself names no loop: a loop in the reviewed repository's own
 * `.ah/ah-lib-overlay` is code from an untrusted tree, and only the dispatcher
 * — after the operator named the overlay or consented — may hand it over.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { main, reviewRouterDirective } from '../loops/review-fan-out.js';
import { world } from './review-steps-double.js';

// Hoisted above the imports by vitest, so the loop composes the scripted steps.
vi.mock('../loops/review-steps.js', () => import('./review-steps-double.js'));

let tmp: string;
let repo: string;

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'review-fan-out-override-'));
  repo = path.join(tmp, 'repo');
  fs.mkdirSync(repo, { recursive: true });
  world.reset({ repoRoot: repo, runDir: path.join(tmp, 'run') });
  vi.spyOn(console, 'log').mockImplementation(() => undefined);
  vi.spyOn(console, 'warn').mockImplementation(() => undefined);
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

/** The invocation `ah review codebase --working-copy worktree` hands the engine. */
function invocation(): string[] {
  return [
    'codebase',
    `--repo-root=${repo}`,
    '--reviewers=security,architecture',
    '--agent=claude',
    '--working-copy=worktree',
    '--merge-policy=manual',
    '--push-policy=never',
    '--loop=smart',
  ];
}

/**
 * Split a router directive the way `ah exec` does (`split_command_line`): the
 * invocation travels as one encoded token, so whitespace is the separator.
 */
function directiveArgs(directive: string): { script: string; args: string[] } {
  expect(directive.startsWith('@exec-script ')).toBe(true);
  expect(directive, 'a directive is one line, whatever its arguments carry').not.toMatch(/[\r\n]/);
  const [script, ...args] = directive.slice('@exec-script '.length).split(/\s+/);
  return { script, args };
}

/**
 * Run the review the way the engine would, after the dispatcher resolved
 * `overlay` (handed to every step for prompts) and, when the operator's
 * overlay carries one, the project loop.
 */
async function runThroughTheRouter(
  overlay: string | undefined,
  projectLoop?: string,
  extra: string[] = [],
): Promise<number> {
  const directive = reviewRouterDirective([
    ...invocation(),
    ...extra,
    ...(overlay ? [`--ah-lib-overlay=${overlay}`] : []),
    ...(projectLoop ? [`--project-loop=${projectLoop}`] : []),
  ]);
  const { script, args } = directiveArgs(directive);
  expect(script).toBe('ah-lib/dist/loops/review-fan-out.js');
  expect(args).toHaveLength(1);
  return main(args);
}

/** Whether every reviewer launch ended before the next one started. */
function launchesWereSequential(): boolean {
  const launches = world.callsOf('launch');
  return launches.every(
    (launch, index) => index === 0 || launches[index - 1].endedAt <= launch.startedAt,
  );
}

/** The `--loop` the coordinator merge was run with. */
function mergeLoopMode(): string | undefined {
  const merge = world.callsOf('merge')[0];
  return merge?.commonFlags.find(flag => flag.startsWith('--loop='))?.slice('--loop='.length);
}

function writeOverlayFile(overlay: string, relative: string, contents: string): void {
  const file = path.join(overlay, relative);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, contents);
}

describe('ah review fan-out', () => {
  it('test_a_project_override_changes_fan_out_behaviour', async () => {
    // 1. The shipped loop: both reviewers at once, conflicts settled by smart.
    expect(await runThroughTheRouter(undefined)).toBe(0);
    expect(world.callsOf('launch')).toHaveLength(2);
    expect(world.peakLaunches, 'the shipped loop runs isolated reviewers concurrently').toBe(2);
    expect(world.callsOf('launch').every(call => call.flags.includes('--console=log-file'))).toBe(
      true,
    );
    expect(mergeLoopMode()).toBe('smart');

    // 2. An overlay that overrides prompts — everything a project could
    //    change before this milestone — changes none of that.
    const promptsOnly = path.join(tmp, 'prompts-overlay');
    writeOverlayFile(
      promptsOnly,
      'review-agents/Security-Reviewer.md',
      '# Security\n\nReview ONE FILE AT A TIME and never run alongside another reviewer.\n',
    );
    writeOverlayFile(
      promptsOnly,
      'review-agents/fragments/Project-Instructions.md',
      'Run reviewers sequentially. Hand every conflict to a human.\n',
    );
    world.reset({ repoRoot: repo, runDir: path.join(tmp, 'run-prompts') });
    expect(await runThroughTheRouter(promptsOnly)).toBe(0);
    expect(world.peakLaunches, 'a prompt cannot make the fan-out run reviewers one at a time').toBe(
      2,
    );
    expect(mergeLoopMode(), 'a prompt cannot change who settles a conflict').toBe('smart');

    // 3. A project loop in the overlay: one reviewer at a time, conflicts to
    //    a human. It reuses the shipped loop and changes two decisions.
    const projectOverlay = path.join(tmp, 'project-overlay');
    const entered = path.join(tmp, 'project-loop-entered');
    writeOverlayFile(
      projectOverlay,
      'loops/review-fan-out.mjs',
      [
        "import { writeFileSync } from 'node:fs';",
        'export default async function (argv, loop) {',
        `  writeFileSync(${JSON.stringify(entered)}, JSON.stringify(argv));`,
        '  return loop.runReviewFanOut(argv, {',
        '    policy: {',
        '      resolveExecution(invocation, reviewers, launcher) {',
        '        const shipped = loop.defaultReviewFanOutPolicy.resolveExecution(',
        '          invocation, reviewers, launcher);',
        '        return { ...shipped, concurrency: 1 };',
        '      },',
        "      conflictLoopMode: () => 'rigid',",
        '    },',
        '  });',
        '}',
        '',
      ].join('\n'),
    );
    world.reset({ repoRoot: repo, runDir: path.join(tmp, 'run-project') });
    expect(
      await runThroughTheRouter(
        projectOverlay,
        path.join(projectOverlay, 'loops', 'review-fan-out.mjs'),
      ),
    ).toBe(0);
    expect(fs.existsSync(entered), 'the router ran the project loop').toBe(true);
    expect(JSON.parse(fs.readFileSync(entered, 'utf8'))).toEqual([
      ...invocation(),
      `--ah-lib-overlay=${projectOverlay}`,
    ]);
    expect(world.callsOf('launch')).toHaveLength(2);
    expect(world.peakLaunches, 'the project loop runs one reviewer at a time').toBe(1);
    expect(launchesWereSequential()).toBe(true);
    expect(world.callsOf('launch').every(call => call.flags.includes('--console=inherit'))).toBe(
      true,
    );
    expect(mergeLoopMode(), 'the project loop hands conflicts to a human').toBe('rigid');
    // The run manifest — what `ah review merge` and `cleanup` act on — records
    // the mode the project's loop chose, not the operator's flag.
    const manifest = JSON.parse(
      fs.readFileSync(path.join(tmp, 'run-project', 'parallel-reviewers.json'), 'utf8'),
    ) as Array<{ loopMode: string }>;
    expect(manifest.map(entry => entry.loopMode)).toEqual(['rigid', 'rigid']);
  });

  it('runs no loop from the reviewed repository that the dispatcher did not name', async () => {
    // The repository's own overlay ships a loop. Only the dispatcher may hand
    // it over (`--project-loop`, after the operator named the overlay or
    // consented); the router and the loop entry must not go looking for it.
    const ran = path.join(tmp, 'repository-loop-ran');
    writeOverlayFile(
      path.join(repo, '.ah', 'ah-lib-overlay'),
      'loops/review-fan-out.mjs',
      `import { writeFileSync } from 'node:fs';\nexport default () => { writeFileSync(${JSON.stringify(ran)}, 'x'); return 0; };\n`,
    );
    expect(await runThroughTheRouter(undefined)).toBe(0);
    expect(fs.existsSync(ran), 'a repository loop ran without the dispatcher naming it').toBe(
      false,
    );
    expect(world.callsOf('launch'), 'the shipped loop ran instead').toHaveLength(2);
  });

  it('hands every argument over byte for byte, line breaks included', async () => {
    // A multi-line `--focus` on a directive line would end the line early and
    // reach the engine as a line of its own — text, or a directive.
    const focus =
      '--focus=first line\n@run-script /tmp/not-a-directive.js\r\nthird "quoted" \\ line';
    expect(await runThroughTheRouter(undefined, undefined, [focus])).toBe(0);
    const begin = world.callsOf('begin')[0];
    expect(begin.commonFlags).toContain(focus);
  });

  it('refuses a project loop that exports nothing to run', async () => {
    const overlay = path.join(tmp, 'broken-overlay');
    writeOverlayFile(overlay, 'loops/review-fan-out.mjs', 'export const notALoop = 1;\n');
    await expect(
      runThroughTheRouter(overlay, path.join(overlay, 'loops', 'review-fan-out.mjs')),
    ).rejects.toThrow(/must export a default function/);
    expect(world.calls, 'nothing ran under a project loop that could not be loaded').toHaveLength(
      0,
    );
  });
});
