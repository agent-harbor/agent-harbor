/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The delegating harness's optional file APIs (Delegating-Agent-Harness.md
 * § Optional File APIs): with `includeFileApis` the host exposes `d.read()`,
 * `d.write()` and `d.ls()` with the coding harness's signatures, and the
 * system prompt declares them; without it neither the global nor the prompt
 * carries them.
 *
 * Each test writes its own log under the OS temp directory and prints the
 * log's path and size only when it fails.
 */

import { describe, it, expect, beforeEach, afterEach, type TestContext } from 'vitest';
import * as fs from 'node:fs/promises';
import * as fsSync from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';

import { DelegatingHarnessImpl, type DelegatingHarnessImplConfig } from '../harness-impl.js';
import { buildSystemPrompt } from '../system-prompt.js';
import { runDelegatingAgentLoop, type LlmMessage } from '../agent-loop.js';
import type { SubAgentConfig } from '../harness-types.js';

// =============================================================================
// Per-test workspace and log
// =============================================================================

const LOG_DIR = path.join(os.tmpdir(), 'ah-delegating-agent-harness-tests');

let workspace: string;
let logPath: string;

/** Append one line to this test's log file. */
function log(line: string): void {
  fsSync.appendFileSync(logPath, `${line}\n`);
}

beforeEach(async (ctx: TestContext) => {
  workspace = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-delegating-file-apis-'));
  await fs.mkdir(LOG_DIR, { recursive: true });
  const slug = ctx.task.name.replace(/[^A-Za-z0-9_-]+/g, '_').slice(0, 80);
  logPath = path.join(LOG_DIR, `${slug}-${process.pid}-${Date.now()}.log`);
  fsSync.writeFileSync(logPath, `test: ${ctx.task.name}\nworkspace: ${workspace}\n`);
  ctx.onTestFailed(() => {
    const size = fsSync.existsSync(logPath) ? fsSync.statSync(logPath).size : 0;
    console.error(`test log: ${logPath} (${size} bytes)`);
  });
});

afterEach(async () => {
  await fs.rm(workspace, { recursive: true, force: true });
});

/** Host callbacks that never reach a server: these tests spawn no sub-agents. */
function hostCallbacks(): Pick<
  DelegatingHarnessImplConfig,
  'createSession' | 'subscribeToSession' | 'cancelSession' | 'onSay' | 'onAsk'
> {
  return {
    createSession: async () => {
      throw new Error('createSession is not expected in this test');
    },
    subscribeToSession: () => () => {},
    cancelSession: async () => {},
    onSay: async (text: string) => log(`say: ${text}`),
    onAsk: async () => '',
  };
}

function makeHarness(extra: Partial<DelegatingHarnessImplConfig> = {}): DelegatingHarnessImpl {
  return new DelegatingHarnessImpl({
    task: 'coordinate the work',
    root: workspace,
    ...hostCallbacks(),
    ...extra,
  });
}

// =============================================================================
// DelegatingHarnessImpl
// =============================================================================

describe('DelegatingHarnessImpl file APIs', () => {
  it('test_delegating_harness_with_file_apis', async () => {
    await fs.writeFile(
      path.join(workspace, 'AGENTS.md'),
      '# Delegation policy\nKeep sub-tasks small.',
    );
    const d = makeHarness({ includeFileApis: true });

    expect(typeof d.read).toBe('function');
    expect(typeof d.write).toBe('function');
    expect(typeof d.ls).toBe('function');
    expect(d.contextTracker).toBeDefined();

    // write() creates parent directories; append adds to the file.
    await d.write!('notes/plan.md', 'step 1\n');
    await d.write!('notes/plan.md', 'step 2\n', { append: true });
    expect(await fs.readFile(path.join(workspace, 'notes/plan.md'), 'utf-8')).toBe(
      'step 1\nstep 2\n',
    );

    // ls() lists one directory, or the whole tree with `recursive`.
    expect(await d.ls!('notes')).toEqual(['plan.md']);
    expect((await d.ls!()).sort()).toEqual(['AGENTS.md', 'notes']);
    expect((await d.ls!('.', { recursive: true })).sort()).toEqual([
      'AGENTS.md',
      'notes',
      'notes/plan.md',
    ]);

    // read() is the enriched read: the requested file and the AGENTS.md
    // policy above it, each in a <file-contents> tag.
    const first = await d.read!('notes/plan.md');
    log(`first read:\n${first}`);
    expect(first).toContain('path="notes/plan.md"');
    expect(first).toContain('step 1\nstep 2');
    expect(first).toContain('path="AGENTS.md"');
    expect(first).toContain('Keep sub-tasks small.');

    // The harness's context tracker holds the policy once: a second file
    // under the same AGENTS.md does not repeat it.
    await d.write!('notes/other.md', 'other');
    const second = await d.read!('notes/other.md');
    log(`second read:\n${second}`);
    expect(second).toContain('path="notes/other.md"');
    expect(second).not.toContain('Keep sub-tasks small.');
  });

  it('exposes no file APIs unless includeFileApis is set', () => {
    for (const d of [makeHarness(), makeHarness({ includeFileApis: false })]) {
      expect(d.read).toBeUndefined();
      expect(d.write).toBeUndefined();
      expect(d.ls).toBeUndefined();
      expect(d.contextTracker).toBeUndefined();
    }
  });

  it('refuses paths outside the allowed roots', async () => {
    const outside = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-delegating-outside-'));
    try {
      await fs.writeFile(path.join(outside, 'secret.txt'), 'secret');
      const d = makeHarness({ includeFileApis: true });
      const escape = path.relative(workspace, path.join(outside, 'secret.txt'));
      log(`escape path: ${escape}`);

      await expect(d.write!(escape, 'overwritten')).rejects.toThrow(/outside allowed roots/);
      await expect(d.ls!(outside)).rejects.toThrow(/outside allowed roots/);
      await expect(d.read!(escape)).rejects.toThrow(/outside allowed roots/);
      expect(await fs.readFile(path.join(outside, 'secret.txt'), 'utf-8')).toBe('secret');
    } finally {
      await fs.rm(outside, { recursive: true, force: true });
    }
  });

  it('allows every root the host lists in allowedRoots', async () => {
    const extra = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-delegating-extra-root-'));
    try {
      const d = makeHarness({ includeFileApis: true, allowedRoots: [workspace, extra] });
      await d.write!(path.join(extra, 'shared.txt'), 'shared');
      expect(await d.ls!(extra)).toEqual(['shared.txt']);
      expect(await d.read!(path.join(extra, 'shared.txt'))).toContain('shared');
    } finally {
      await fs.rm(extra, { recursive: true, force: true });
    }
  });
});

// =============================================================================
// System prompt
// =============================================================================

describe('buildSystemPrompt file API declarations', () => {
  const declarations = [
    'read(path: string, opts?: CommonOpts): Promise<string>;',
    'write(path: string, text: string,',
    'ls(path?: string,',
  ];

  it('declares d.read/d.write/d.ls when includeFileApis is set', () => {
    const prompt = buildSystemPrompt({
      task: 't',
      workspaceRoot: workspace,
      includeFileApis: true,
    });
    log(prompt);
    for (const decl of declarations) expect(prompt).toContain(decl);
  });

  it('declares no file APIs otherwise', () => {
    for (const includeFileApis of [undefined, false]) {
      const prompt = buildSystemPrompt({ task: 't', workspaceRoot: workspace, includeFileApis });
      for (const decl of declarations) expect(prompt).not.toContain(decl);
    }
  });
});

// =============================================================================
// Agent loop
// =============================================================================

describe('runDelegatingAgentLoop', () => {
  /** Run one turn of the loop with a scripted model reply. */
  async function runOneTurn(snippet: string, includeFileApis?: boolean) {
    const prompts: LlmMessage[][] = [];
    const spawned: SubAgentConfig[] = [];
    const result = await runDelegatingAgentLoop({
      task: 'coordinate the work',
      workspaceRoot: workspace,
      maxTurns: 1,
      includeFileApis,
      sendToLlm: async messages => {
        prompts.push(messages.map(m => ({ ...m })));
        return snippet;
      },
      createSession: async config => {
        spawned.push(config);
        return { sessionId: `sub-${spawned.length}` };
      },
      subscribeToSession: () => () => {},
      cancelSession: async () => {},
      onSay: async text => log(`say: ${text}`),
      onEvent: event => log(`event: ${JSON.stringify(event)}`),
    });
    const systemPrompt = prompts[0]?.[0]?.content ?? '';
    return { result, systemPrompt, spawned };
  }

  it('runs a snippet written against the prompt global `d`', async () => {
    const { result, systemPrompt, spawned } = await runOneTurn(
      [
        "const agent = await d.spawnAgent({ task: 'write the tests' });",
        "d.done({ status: 'solved', summary: 'spawned ' + agent.id });",
      ].join('\n'),
    );

    expect(systemPrompt).toContain('declare const d: DelegatingHarness;');
    expect(spawned).toEqual([{ task: 'write the tests' }]);
    expect(result.finalResult).toMatchObject({ status: 'solved', summary: 'spawned sub-1' });
  });

  it('with includeFileApis the snippet uses d.read/d.write/d.ls', async () => {
    await fs.writeFile(path.join(workspace, 'AGENTS.md'), '# Policy\nRun the tests.');
    const { result, systemPrompt } = await runOneTurn(
      [
        "await d.write('out/summary.txt', 'all good');",
        "const listing = await d.ls('out');",
        "const text = await d.read('out/summary.txt');",
        "d.done({ status: 'solved', summary: 'files', data: { listing, text } });",
      ].join('\n'),
      true,
    );

    expect(systemPrompt).toContain('read(path: string, opts?: CommonOpts): Promise<string>;');
    expect(result.finalResult?.status).toBe('solved');
    const data = result.finalResult?.data as { listing: string[]; text: string };
    expect(data.listing).toEqual(['summary.txt']);
    expect(data.text).toContain('path="out/summary.txt"');
    expect(data.text).toContain('all good');
    expect(data.text).toContain('Run the tests.');
    expect(await fs.readFile(path.join(workspace, 'out/summary.txt'), 'utf-8')).toBe('all good');
  });

  it('without includeFileApis the snippet sees no file APIs', async () => {
    const { result, systemPrompt } = await runOneTurn(
      "d.done({ status: 'solved', summary: [typeof d.read, typeof d.write, typeof d.ls].join(',') });",
    );

    expect(systemPrompt).not.toContain('read(path: string');
    expect(result.finalResult).toMatchObject({
      status: 'solved',
      summary: 'undefined,undefined,undefined',
    });
  });
});
