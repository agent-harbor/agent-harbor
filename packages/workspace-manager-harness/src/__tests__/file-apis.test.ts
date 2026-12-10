/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace-manager harness's optional file APIs
 * (Workspace-Manager-Harness.md § Optional File APIs): with `includeFileApis`
 * the host exposes `m.read()`, `m.write()` and `m.ls()` for direct workspace
 * access, and the system prompt declares them; without it neither the global
 * nor the prompt carries them.
 *
 * Each test writes its own log under the OS temp directory and prints the
 * log's path and size only when it fails.
 */

import { describe, it, expect, beforeEach, afterEach, type TestContext } from 'vitest';
import * as fs from 'node:fs/promises';
import * as fsSync from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';

import { ManagerHarnessImpl, type ManagerHarnessImplConfig } from '../harness-impl.js';
import { buildSystemPrompt } from '../system-prompt.js';
import { runManagerAgentLoop, type LlmMessage } from '../agent-loop.js';

// =============================================================================
// Per-test workspace and log
// =============================================================================

const LOG_DIR = path.join(os.tmpdir(), 'ah-workspace-manager-harness-tests');

let workspace: string;
let logPath: string;

/** Append one line to this test's log file. */
function log(line: string): void {
  fsSync.appendFileSync(logPath, `${line}\n`);
}

beforeEach(async (ctx: TestContext) => {
  workspace = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-manager-file-apis-'));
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

function makeHarness(extra: Partial<ManagerHarnessImplConfig> = {}): ManagerHarnessImpl {
  return new ManagerHarnessImpl({
    task: 'orchestrate the milestone',
    root: workspace,
    onSay: async (text: string) => log(`say: ${text}`),
    onAsk: async () => '',
    ...extra,
  });
}

// =============================================================================
// ManagerHarnessImpl
// =============================================================================

describe('ManagerHarnessImpl file APIs', () => {
  it('test_workspace_manager_harness_with_file_apis', async () => {
    await fs.writeFile(
      path.join(workspace, 'AGENTS.md'),
      '# Manager policy\nOne milestone at a time.',
    );
    const m = makeHarness({ includeFileApis: true });

    expect(typeof m.read).toBe('function');
    expect(typeof m.write).toBe('function');
    expect(typeof m.ls).toBe('function');
    expect(m.contextTracker).toBeDefined();

    // write() creates parent directories; append adds to the file.
    await m.write!('plans/m1.org', '* M1\n');
    await m.write!('plans/m1.org', '* M2\n', { append: true });
    expect(await fs.readFile(path.join(workspace, 'plans/m1.org'), 'utf-8')).toBe('* M1\n* M2\n');

    // ls() lists one directory, or the whole tree with `recursive`.
    expect(await m.ls!('plans')).toEqual(['m1.org']);
    expect((await m.ls!()).sort()).toEqual(['AGENTS.md', 'plans']);
    expect((await m.ls!('.', { recursive: true })).sort()).toEqual([
      'AGENTS.md',
      'plans',
      'plans/m1.org',
    ]);

    // read() is the enriched read: the requested file and the AGENTS.md
    // policy above it, each in a <file-contents> tag.
    const first = await m.read!('plans/m1.org');
    log(`first read:\n${first}`);
    expect(first).toContain('path="plans/m1.org"');
    expect(first).toContain('* M1\n* M2');
    expect(first).toContain('path="AGENTS.md"');
    expect(first).toContain('One milestone at a time.');

    // The harness's context tracker holds the policy once: a second file
    // under the same AGENTS.md does not repeat it.
    await m.write!('plans/m2.org', '* M3');
    const second = await m.read!('plans/m2.org');
    log(`second read:\n${second}`);
    expect(second).toContain('path="plans/m2.org"');
    expect(second).not.toContain('One milestone at a time.');
  });

  it('exposes no file APIs unless includeFileApis is set', () => {
    for (const m of [makeHarness(), makeHarness({ includeFileApis: false })]) {
      expect(m.read).toBeUndefined();
      expect(m.write).toBeUndefined();
      expect(m.ls).toBeUndefined();
      expect(m.contextTracker).toBeUndefined();
    }
  });

  it('refuses paths outside the allowed roots', async () => {
    const outside = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-manager-outside-'));
    try {
      await fs.writeFile(path.join(outside, 'secret.txt'), 'secret');
      const m = makeHarness({ includeFileApis: true });
      const escape = path.relative(workspace, path.join(outside, 'secret.txt'));
      log(`escape path: ${escape}`);

      await expect(m.write!(escape, 'overwritten')).rejects.toThrow(/outside allowed roots/);
      await expect(m.ls!(outside)).rejects.toThrow(/outside allowed roots/);
      await expect(m.read!(escape)).rejects.toThrow(/outside allowed roots/);
      expect(await fs.readFile(path.join(outside, 'secret.txt'), 'utf-8')).toBe('secret');
    } finally {
      await fs.rm(outside, { recursive: true, force: true });
    }
  });

  it('allows every root the host lists in allowedRoots', async () => {
    const extra = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-manager-extra-root-'));
    try {
      const m = makeHarness({ includeFileApis: true, allowedRoots: [workspace, extra] });
      await m.write!(path.join(extra, 'shared.txt'), 'shared');
      expect(await m.ls!(extra)).toEqual(['shared.txt']);
      expect(await m.read!(path.join(extra, 'shared.txt'))).toContain('shared');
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

  it('declares m.read/m.write/m.ls when includeFileApis is set', () => {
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

describe('runManagerAgentLoop file APIs', () => {
  /** Run one turn of the loop with a scripted model reply. */
  async function runOneTurn(snippet: string, includeFileApis?: boolean) {
    const prompts: LlmMessage[][] = [];
    const result = await runManagerAgentLoop({
      task: 'orchestrate the milestone',
      workspaceRoot: workspace,
      maxTurns: 1,
      includeFileApis,
      sendToLlm: async messages => {
        prompts.push(messages.map(msg => ({ ...msg })));
        return snippet;
      },
      onSay: async text => log(`say: ${text}`),
      onEvent: event => log(`event: ${JSON.stringify(event)}`),
    });
    const systemPrompt = prompts[0]?.[0]?.content ?? '';
    return { result, systemPrompt };
  }

  it('with includeFileApis the snippet uses m.read/m.write/m.ls', async () => {
    await fs.writeFile(path.join(workspace, 'AGENTS.md'), '# Policy\nUpdate the status file.');
    const { result, systemPrompt } = await runOneTurn(
      [
        "await m.write('notes/next.md', 'review M2');",
        "const listing = await m.ls('notes');",
        "const text = await m.read('notes/next.md');",
        "m.done({ status: 'solved', summary: 'files', data: { listing, text } });",
      ].join('\n'),
      true,
    );

    expect(systemPrompt).toContain('read(path: string, opts?: CommonOpts): Promise<string>;');
    expect(result.finalResult?.status).toBe('solved');
    const data = result.finalResult?.data as { listing: string[]; text: string };
    expect(data.listing).toEqual(['next.md']);
    expect(data.text).toContain('path="notes/next.md"');
    expect(data.text).toContain('review M2');
    expect(data.text).toContain('Update the status file.');
    expect(await fs.readFile(path.join(workspace, 'notes/next.md'), 'utf-8')).toBe('review M2');
  });

  it('without includeFileApis the snippet sees no file APIs', async () => {
    const { result, systemPrompt } = await runOneTurn(
      "m.done({ status: 'solved', summary: [typeof m.read, typeof m.write, typeof m.ls].join(',') });",
    );

    expect(systemPrompt).not.toContain('read(path: string');
    expect(result.finalResult).toMatchObject({
      status: 'solved',
      summary: 'undefined,undefined,undefined',
    });
  });
});
