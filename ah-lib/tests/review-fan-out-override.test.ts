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
import { spawnSync } from 'child_process';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  decodeInvocation,
  main,
  parseReviewInvocation,
  reviewRouterDirective,
} from '../loops/review-fan-out.js';
import { ahCalls, ahStdout, fakeAh, fileIdentity, world } from './review-sdk-double.js';

// Hoisted above the imports by vitest, so the loop launches scripted sessions.
vi.mock('@agent-harbor/sdk', () => import('./review-sdk-double.js'));

let tmp: string;
let repo: string;
let ahLog: string;
let printed: string[];
const savedEnv: Record<string, string | undefined> = {};

function setEnv(name: string, value: string | undefined): void {
  if (!(name in savedEnv)) savedEnv[name] = process.env[name];
  if (value === undefined) Reflect.deleteProperty(process.env, name);
  else process.env[name] = value;
}

function git(cwd: string, args: string[]): void {
  const result = spawnSync('git', ['-C', cwd, ...args], { encoding: 'utf8' });
  if (result.status !== 0) throw new Error(`git ${args.join(' ')} failed: ${result.stderr}`);
}

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'review-fan-out-override-'));
  repo = path.join(tmp, 'repo');
  fs.mkdirSync(repo, { recursive: true });
  git(repo, ['init', '-q', '-b', 'main']);
  fs.writeFileSync(path.join(repo, '.gitignore'), 'target/\n');
  git(repo, ['add', '.']);
  git(repo, ['-c', 'user.email=t@t', '-c', 'user.name=t', 'commit', '-qm', 'base']);
  ahLog = path.join(tmp, 'ah-calls.jsonl');
  setEnv('AH_BIN', fakeAh(tmp, ahLog, { ok: true, outcome: { kind: 'success', resolutions: [] } }));
  setEnv('AH_LIB_DIR', path.resolve(__dirname, '..'));
  setEnv('AH_LIB_OVERLAY_DIR', undefined);
  setEnv('AH_SESSION_ID', undefined);
  printed = [];
  const capture = (...parts: unknown[]) => {
    printed.push(parts.map(String).join(' '));
  };
  vi.spyOn(console, 'log').mockImplementation(capture);
  vi.spyOn(console, 'warn').mockImplementation(capture);
  vi.spyOn(console, 'error').mockImplementation(capture);
});

afterEach(() => {
  vi.restoreAllMocks();
  for (const [name, value] of Object.entries(savedEnv)) {
    if (value === undefined) Reflect.deleteProperty(process.env, name);
    else process.env[name] = value;
  }
  for (const name of Object.keys(savedEnv)) Reflect.deleteProperty(savedEnv, name);
  fs.rmSync(tmp, { recursive: true, force: true });
});

/** A fresh run directory and the dispatcher's run plan for it. */
function freshRun(name: string): string {
  // A run id of its own, as every real run has: each run's reviewers get
  // branches named after it in the one repository the runs share.
  const runId = `${name}-run`;
  const runDir = path.join(tmp, name, runId);
  fs.mkdirSync(runDir, { recursive: true });
  world.reset({ repoRoot: repo, runDir, runId });
  fs.rmSync(ahLog, { force: true });
  fs.rmSync(`${ahLog}.stdout`, { force: true });
  // Each session lasts until the loop has started following its console, so
  // where that console went is on record.
  world.awaitFollowerIn = ahLog;
  printed.length = 0;
  const planFile = path.join(tmp, `${name}-plan.json`);
  fs.writeFileSync(
    planFile,
    JSON.stringify({
      runId,
      runDir,
      repoRoot: repo,
      reviewers: ['security', 'architecture'],
      subject: { kind: 'codebase', summary: 'Codebase review', fileList: [], diff: null },
      agent: 'claude',
      launcher: { subcommand: 'claude', maxDefaultConcurrent: null },
      launchDisplay: {},
      remoteSandbox: false,
      usesMultiplexer: false,
      promptDir: path.join(runDir, 'prompts'),
      reviewerSessions: {},
      eventsFile: path.join(tmp, `${name}-events.jsonl`),
    }),
  );
  return planFile;
}

/** The invocation `ah review codebase --working-copy worktree` hands the engine. */
function invocation(planFile: string): string[] {
  return [
    'codebase',
    `--repo-root=${repo}`,
    `--run-plan=${planFile}`,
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
 * `overlay` (prompts resolve through it) and, when the operator's overlay
 * carries one, the project loop.
 */
async function runThroughTheRouter(
  planFile: string,
  overlay: string | undefined,
  projectLoop?: string,
  extra: string[] = [],
): Promise<number> {
  if (overlay) setEnv('AH_LIB_OVERLAY_DIR', overlay);
  const directive = reviewRouterDirective([
    ...invocation(planFile),
    ...extra,
    ...(overlay ? [`--ah-lib-overlay=${overlay}`] : []),
    ...(projectLoop ? [`--project-loop=${projectLoop}`] : []),
  ]);
  const { script, args } = directiveArgs(directive);
  expect(script).toBe('ah-lib/dist/loops/review-fan-out.js');
  expect(args).toHaveLength(1);
  return main(args);
}

/** Whether every reviewer session ended before the next one started. */
function launchesWereSequential(): boolean {
  const launches = world.launches();
  return launches.every(
    (launch, index) => index === 0 || launches[index - 1].endedAt <= launch.startedAt,
  );
}

/** The `--loop` the coordinator merge was run with. */
function mergeLoopMode(): string | undefined {
  const merge = ahCalls(ahLog).find(call => call[0] === 'review' && call[1] === 'merge');
  return merge?.find(flag => flag.startsWith('--loop='))?.slice('--loop='.length);
}

/**
 * Where each reviewer session's console was followed to (`ah session logs
 * --follow <id>`): `inherit` when the follower's stdout is this process's own
 * — the terminal the loop was handed — the log file's path when it is that
 * file, by reviewer.
 */
function consoleTargets(): Record<string, string> {
  const terminal = fileIdentity(1);
  const targets: Record<string, string> = {};
  for (const launch of world.launches()) {
    const follower = ahStdout(ahLog).find(
      call =>
        call.argv[0] === 'session' &&
        call.argv[1] === 'logs' &&
        call.argv.includes('--follow') &&
        call.argv.includes(launch.id),
    );
    if (!follower?.stdout) {
      targets[launch.reviewer] = 'not followed';
      continue;
    }
    const logFile = path.join(world.runDir, `ah-review-${launch.reviewer}.log`);
    const same = (other: { dev: number; ino: number }) =>
      other.dev === follower.stdout!.dev && other.ino === follower.stdout!.ino;
    if (same(terminal)) targets[launch.reviewer] = 'inherit';
    else if (fs.existsSync(logFile) && same(fileIdentity(logFile)))
      targets[launch.reviewer] = logFile;
    else targets[launch.reviewer] = 'elsewhere';
  }
  return targets;
}

/** Each reviewer's console log, by reviewer. */
function logFiles(): Record<string, string> {
  return {
    security: path.join(world.runDir, 'ah-review-security.log'),
    architecture: path.join(world.runDir, 'ah-review-architecture.log'),
  };
}

function writeOverlayFile(overlay: string, relative: string, contents: string): void {
  const file = path.join(overlay, relative);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, contents);
}

describe('ah review fan-out', () => {
  it('test_a_project_override_changes_fan_out_behaviour', async () => {
    // 1. The shipped loop: both reviewers at once, conflicts settled by smart.
    expect(await runThroughTheRouter(freshRun('shipped'), undefined)).toBe(0);
    expect(world.launches()).toHaveLength(2);
    expect(world.peak, 'the shipped loop runs isolated reviewers concurrently').toBe(2);
    expect(consoleTargets(), 'several at once, each console goes to its own log').toEqual(
      logFiles(),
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
    expect(await runThroughTheRouter(freshRun('prompts'), promptsOnly)).toBe(0);
    expect(world.peak, 'a prompt cannot make the fan-out run reviewers one at a time').toBe(2);
    expect(mergeLoopMode(), 'a prompt cannot change who settles a conflict').toBe('smart');
    // ... though it does change what the reviewers are told.
    expect(String(world.launches()[0].request.prompt)).toContain(
      'Run reviewers sequentially. Hand every conflict to a human.',
    );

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
    const planFile = freshRun('project');
    expect(
      await runThroughTheRouter(
        planFile,
        projectOverlay,
        path.join(projectOverlay, 'loops', 'review-fan-out.mjs'),
      ),
    ).toBe(0);
    expect(fs.existsSync(entered), 'the router ran the project loop').toBe(true);
    expect(JSON.parse(fs.readFileSync(entered, 'utf8'))).toEqual([
      ...invocation(planFile),
      `--ah-lib-overlay=${projectOverlay}`,
    ]);
    expect(world.launches()).toHaveLength(2);
    expect(world.peak, 'the project loop runs one reviewer at a time').toBe(1);
    expect(launchesWereSequential()).toBe(true);
    expect(consoleTargets(), 'one at a time, each reviewer streams to the terminal').toEqual({
      security: 'inherit',
      architecture: 'inherit',
    });
    expect(mergeLoopMode(), 'the project loop hands conflicts to a human').toBe('rigid');
    // The run manifest — what `ah review merge` and `cleanup` act on — records
    // the mode the project's loop chose, not the operator's flag.
    const manifest = JSON.parse(
      fs.readFileSync(path.join(world.runDir, 'parallel-reviewers.json'), 'utf8'),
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
    expect(await runThroughTheRouter(freshRun('repository'), undefined)).toBe(0);
    expect(fs.existsSync(ran), 'a repository loop ran without the dispatcher naming it').toBe(
      false,
    );
    expect(world.launches(), 'the shipped loop ran instead').toHaveLength(2);
  });

  it('hands every argument over byte for byte, line breaks included', async () => {
    // A multi-line `--focus` on a directive line would end the line early and
    // reach the engine as a line of its own — text, or a directive.
    const focus = 'first line\n@run-script /tmp/not-a-directive.js\r\nthird "quoted" \\ line';
    const planFile = freshRun('focus');
    // The loop is handed exactly the flag the dispatcher passed.
    const { args } = directiveArgs(
      reviewRouterDirective([...invocation(planFile), `--focus=${focus}`]),
    );
    const handedOver = decodeInvocation(args);
    expect(handedOver).toEqual([...invocation(planFile), `--focus=${focus}`]);
    expect(parseReviewInvocation(handedOver).commonFlags).toContain(`--focus=${focus}`);
    expect(await runThroughTheRouter(planFile, undefined, undefined, [`--focus=${focus}`])).toBe(0);
    // It reaches every reviewer's prompt intact.
    expect(String(world.launches()[0].request.prompt)).toContain(`- ${focus}`);
  });

  it('refuses a project loop that exports nothing to run', async () => {
    const overlay = path.join(tmp, 'broken-overlay');
    writeOverlayFile(overlay, 'loops/review-fan-out.mjs', 'export const notALoop = 1;\n');
    const planFile = freshRun('broken');
    await expect(
      runThroughTheRouter(planFile, overlay, path.join(overlay, 'loops', 'review-fan-out.mjs')),
    ).rejects.toThrow(/must export a default function/);
    // Nothing ran under a project loop that could not be loaded: no reviewer,
    // no call to the daemon of any kind, no merge or teardown, no event.
    expect(world.spawns, 'no reviewer session').toHaveLength(0);
    expect(world.sdkCalls, 'no SDK call').toEqual([]);
    expect(ahCalls(ahLog), 'no `ah` command').toEqual([]);
    expect(fs.existsSync(path.join(tmp, 'broken-events.jsonl')), 'no run event').toBe(false);
    expect(fs.readdirSync(world.runDir), 'nothing in the run directory').toEqual([]);
  });
});
