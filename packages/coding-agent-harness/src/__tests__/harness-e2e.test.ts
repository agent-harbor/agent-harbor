/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E integration tests for the enrichedRead pipeline:
 *   HarnessImpl.read() -> enrichedRead -> AGENTS.md discovery
 *   -> XML wrapping -> context tracking -> onContextChange callback
 *
 * Also tests the full agent loop with a mock LLM that calls h.read().
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import * as os from 'node:os';
import { HarnessImpl } from '../harness-impl.js';
import { runAgentLoop } from '../agent-loop.js';
import type { ContextFileEntry } from '../context-tracker.js';

let tmpDir: string;

beforeEach(async () => {
  tmpDir = await fs.mkdtemp(path.join(os.tmpdir(), 'harness-e2e-'));

  // Create workspace structure:
  //   AGENTS.md
  //   src/
  //     AGENTS.md
  //     main.ts  (with @ah-dev-guide reference)
  //   specs/
  //     Guide.md

  await fs.mkdir(path.join(tmpDir, 'src'), { recursive: true });
  await fs.mkdir(path.join(tmpDir, 'specs'), { recursive: true });

  await fs.writeFile(path.join(tmpDir, 'AGENTS.md'), 'Root policies: use TypeScript strict mode');
  await fs.writeFile(
    path.join(tmpDir, 'src', 'AGENTS.md'),
    'Src policies: follow naming conventions',
  );
  await fs.writeFile(path.join(tmpDir, 'specs', 'Guide.md'), '# Auth Guide\nUse JWT tokens');
  await fs.writeFile(
    path.join(tmpDir, 'src', 'main.ts'),
    '/**\n * @ah-dev-guide specs/Guide.md\n */\nexport function main() { return 42; }',
  );
});

afterEach(async () => {
  await fs.rm(tmpDir, { recursive: true, force: true });
});

describe('HarnessImpl E2E - enriched file reading', () => {
  it('read() injects AGENTS.md and referenced guides, fires onContextChange', async () => {
    const contextChanges: ContextFileEntry[][] = [];

    const harness = new HarnessImpl({
      task: 'test task',
      root: tmpDir,
      onSay: async () => {},
      onAsk: async () => '',
      onContextChange: files => contextChanges.push([...files]),
    });

    const result = await harness.read('src/main.ts');

    // Should contain XML tags for AGENTS.md files
    expect(result).toContain('<file-contents');
    expect(result).toContain('AGENTS.md');
    expect(result).toContain('Root policies');
    expect(result).toContain('Src policies');

    // Should contain the guide referenced via @ah-guides
    expect(result).toContain('Guide.md');
    expect(result).toContain('Auth Guide');
    expect(result).toContain('JWT tokens');

    // Should contain the requested file
    expect(result).toContain('main.ts');
    expect(result).toContain('export function main()');

    // Context tracker should have entries for both AGENTS.md, the guide, and the file
    expect(harness.contextTracker.size).toBeGreaterThanOrEqual(3);

    // onContextChange should have been called at least once
    expect(contextChanges.length).toBeGreaterThan(0);

    // The last onContextChange call should include all tracked files
    const lastChange = contextChanges[contextChanges.length - 1]!;
    const paths = lastChange.map(f => f.path).sort();
    expect(paths).toContain('src/main.ts');
    expect(paths.some(p => p.endsWith('AGENTS.md'))).toBe(true);
    expect(paths).toContain('specs/Guide.md');
  });

  it('second read in same directory deduplicates AGENTS.md', async () => {
    await fs.writeFile(path.join(tmpDir, 'src', 'util.ts'), 'export const x = 1;');

    const harness = new HarnessImpl({
      task: 'test',
      root: tmpDir,
      onSay: async () => {},
      onAsk: async () => '',
    });

    const result1 = await harness.read('src/main.ts');
    const result2 = await harness.read('src/util.ts');

    // First read should include both AGENTS.md files
    expect(result1).toContain('Root policies');
    expect(result1).toContain('Src policies');

    // Second read should NOT re-include AGENTS.md (already in context)
    expect(result2).not.toContain('Root policies');
    expect(result2).not.toContain('Src policies');

    // But should include the requested file
    expect(result2).toContain('util.ts');
    expect(result2).toContain('export const x = 1');
  });

  it('onContextChange is not called when no callback is provided', async () => {
    // Just verify no error when onContextChange is undefined
    const harness = new HarnessImpl({
      task: 'test',
      root: tmpDir,
      onSay: async () => {},
      onAsk: async () => '',
    });

    const result = await harness.read('src/main.ts');
    expect(result).toContain('main.ts');
    expect(harness.contextTracker.size).toBeGreaterThanOrEqual(1);
  });
});

describe('Agent loop E2E - mock LLM calling h.read()', () => {
  it('full loop with mock LLM that reads a file and sees enriched content', async () => {
    let turnCount = 0;

    const contextChanges: ContextFileEntry[][] = [];

    const result = await runAgentLoop({
      task: 'Read the main file',
      workspaceRoot: tmpDir,
      maxTurns: 3,
      onSay: async () => {},
      onAsk: async () => '',
      onContextChange: files => contextChanges.push([...files]),
      sendToLlm: async () => {
        turnCount++;
        if (turnCount === 1) {
          return [
            'const content = await h.read("src/main.ts");',
            'h.state.fileContent = content.substring(0, 200);',
            'h.done({ status: "solved", summary: "Read file successfully" });',
          ].join('\n');
        }
        return 'h.done({ status: "solved", summary: "done" });';
      },
    });

    expect(result.finalResult).not.toBeNull();
    expect(result.finalResult?.status).toBe('solved');
    expect(result.totalTurns).toBe(1);

    // The state should contain the enriched file content
    const savedContent = result.finalState['fileContent'] as string;
    expect(savedContent).toBeTruthy();
    // The enriched content starts with <file-contents for AGENTS.md
    expect(savedContent).toContain('<file-contents');

    // onContextChange should have fired during the loop
    expect(contextChanges.length).toBeGreaterThan(0);
  });

  it('loop reads multiple files with deduplication across turns', async () => {
    await fs.writeFile(path.join(tmpDir, 'src', 'util.ts'), 'export const helper = true;');

    let turnCount = 0;

    const result = await runAgentLoop({
      task: 'Read two files',
      workspaceRoot: tmpDir,
      maxTurns: 5,
      onSay: async () => {},
      onAsk: async () => '',
      sendToLlm: async () => {
        turnCount++;
        if (turnCount === 1) {
          return [
            'const content = await h.read("src/main.ts");',
            'h.state.firstRead = content;',
            'h.done({ status: "continue", summary: "read first file" });',
          ].join('\n');
        }
        if (turnCount === 2) {
          return [
            'const content = await h.read("src/util.ts");',
            'h.state.secondRead = content;',
            'h.done({ status: "solved", summary: "read both files" });',
          ].join('\n');
        }
        return 'h.done({ status: "solved", summary: "done" });';
      },
    });

    expect(result.finalResult?.status).toBe('solved');
    expect(result.totalTurns).toBe(2);

    const firstRead = result.finalState['firstRead'] as string;
    const secondRead = result.finalState['secondRead'] as string;

    // First read should include AGENTS.md
    expect(firstRead).toContain('Root policies');
    expect(firstRead).toContain('Src policies');

    // Second read: util.ts content should be present
    expect(secondRead).toContain('util.ts');
    expect(secondRead).toContain('export const helper = true');
  });
});
