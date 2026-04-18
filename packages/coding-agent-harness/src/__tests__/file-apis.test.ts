/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Integration tests for enrichedRead() — AGENTS.md injection,
 * @ah-dev-guide / @ah-spec resolution, and context tracker deduplication.
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import * as os from 'node:os';
import { enrichedRead } from '../file-apis.js';
import { ContextTracker } from '../context-tracker.js';

let tmpDir: string;
let contextTracker: ContextTracker;

beforeEach(async () => {
  tmpDir = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-file-apis-'));
  contextTracker = new ContextTracker();
});

afterEach(async () => {
  await fs.rm(tmpDir, { recursive: true, force: true });
});

function makeConfig(root?: string) {
  const workspaceRoot = root ?? tmpDir;
  return {
    workspaceRoot,
    allowedRoots: [workspaceRoot],
    contextTracker,
    onContextChange: () => {},
  };
}

describe('enrichedRead', () => {
  it('wraps file contents in <file-contents> tags', async () => {
    await fs.writeFile(path.join(tmpDir, 'hello.ts'), 'console.log("hi");');

    const result = await enrichedRead(path.join(tmpDir, 'hello.ts'), makeConfig());

    expect(result).toContain('<file-contents');
    expect(result).toContain('path="hello.ts"');
    expect(result).toContain('relevancy="Requested file"');
    expect(result).toContain('console.log("hi");');
    expect(result).toContain('</file-contents>');
  });

  it('injects AGENTS.md from the same directory', async () => {
    await fs.writeFile(path.join(tmpDir, 'AGENTS.md'), '# Policy\nDo not break things.');
    await fs.writeFile(path.join(tmpDir, 'app.ts'), 'export const x = 1;');

    const result = await enrichedRead(path.join(tmpDir, 'app.ts'), makeConfig());

    expect(result).toContain('path="AGENTS.md"');
    expect(result).toContain('Do not break things.');
    expect(result).toContain('path="app.ts"');
    expect(result).toContain('export const x = 1;');
  });

  it('injects AGENTS.md from both subdirectory and root', async () => {
    const sub = path.join(tmpDir, 'src');
    await fs.mkdir(sub);

    await fs.writeFile(path.join(tmpDir, 'AGENTS.md'), '# Root policy');
    await fs.writeFile(path.join(sub, 'AGENTS.md'), '# Src policy');
    await fs.writeFile(path.join(sub, 'index.ts'), 'export {};');

    const result = await enrichedRead(path.join(sub, 'index.ts'), makeConfig());

    expect(result).toContain('# Root policy');
    expect(result).toContain('# Src policy');
    expect(result).toContain('path="src/index.ts"');
  });

  it('resolves @ah-dev-guide references and includes guide content', async () => {
    const guidesDir = path.join(tmpDir, '.ah-guides');
    await fs.mkdir(guidesDir);
    await fs.writeFile(path.join(guidesDir, 'style.md'), '# Style Guide\nUse 2-space indent.');

    const sourceContent = `/**\n * @ah-dev-guide .ah-guides/style.md\n */\nexport function foo() {}`;
    await fs.writeFile(path.join(tmpDir, 'foo.ts'), sourceContent);

    const result = await enrichedRead(path.join(tmpDir, 'foo.ts'), makeConfig());

    expect(result).toContain('path=".ah-guides/style.md"');
    expect(result).toContain('Development guide for');
    expect(result).toContain('Use 2-space indent.');
    expect(result).toContain('path="foo.ts"');
  });

  it('resolves @ah-spec references and includes spec content', async () => {
    const specsDir = path.join(tmpDir, 'specs');
    await fs.mkdir(specsDir);
    await fs.writeFile(path.join(specsDir, 'api.md'), '# API Spec\nUse REST conventions.');

    const sourceContent = `/**\n * @ah-spec specs/api.md\n */\nexport function bar() {}`;
    await fs.writeFile(path.join(tmpDir, 'bar.ts'), sourceContent);

    const result = await enrichedRead(path.join(tmpDir, 'bar.ts'), makeConfig());

    expect(result).toContain('path="specs/api.md"');
    expect(result).toContain('Specification for');
    expect(result).toContain('Use REST conventions.');
    expect(result).toContain('path="bar.ts"');
  });

  it('tracks all injected files in the context tracker', async () => {
    const guidesDir = path.join(tmpDir, '.ah-guides');
    await fs.mkdir(guidesDir);
    await fs.writeFile(path.join(guidesDir, 'testing.md'), '# Testing Guide');
    await fs.writeFile(path.join(tmpDir, 'AGENTS.md'), '# Policy');

    const sourceContent = `/**\n * @ah-dev-guide .ah-guides/testing.md\n */\nexport const t = 1;`;
    await fs.writeFile(path.join(tmpDir, 'src.ts'), sourceContent);

    await enrichedRead(path.join(tmpDir, 'src.ts'), makeConfig());

    const tracked = contextTracker.getIncludedFiles();
    expect(tracked).toHaveLength(3);
    const paths = tracked.map(f => f.path).sort();
    expect(paths).toEqual(['.ah-guides/testing.md', 'AGENTS.md', 'src.ts']);
  });

  it('does not duplicate AGENTS.md on second read in same directory', async () => {
    await fs.writeFile(path.join(tmpDir, 'AGENTS.md'), '# Policy');
    await fs.writeFile(path.join(tmpDir, 'a.ts'), 'const a = 1;');
    await fs.writeFile(path.join(tmpDir, 'b.ts'), 'const b = 2;');

    const result1 = await enrichedRead(path.join(tmpDir, 'a.ts'), makeConfig());
    expect(result1).toContain('path="AGENTS.md"');

    const result2 = await enrichedRead(path.join(tmpDir, 'b.ts'), makeConfig());
    // AGENTS.md should NOT appear in second read since it's already tracked
    expect(result2).not.toContain('path="AGENTS.md"');
    expect(result2).toContain('path="b.ts"');
  });

  it('works with file that has no frontmatter references', async () => {
    await fs.writeFile(path.join(tmpDir, 'AGENTS.md'), '# Root rules');
    await fs.writeFile(path.join(tmpDir, 'plain.ts'), '// no guides\nexport {}');

    const result = await enrichedRead(path.join(tmpDir, 'plain.ts'), makeConfig());

    expect(result).toContain('path="AGENTS.md"');
    expect(result).toContain('path="plain.ts"');
    // Only 2 files tracked (AGENTS.md + the file itself)
    expect(contextTracker.size).toBe(2);
  });

  it('deduplicates guide references across multiple reads', async () => {
    const guidesDir = path.join(tmpDir, '.ah-guides');
    await fs.mkdir(guidesDir);
    await fs.writeFile(path.join(guidesDir, 'shared.md'), '# Shared Guide');

    const src1 = `/**\n * @ah-dev-guide .ah-guides/shared.md\n */\nexport const a = 1;`;
    const src2 = `/**\n * @ah-dev-guide .ah-guides/shared.md\n */\nexport const b = 2;`;
    await fs.writeFile(path.join(tmpDir, 'a.ts'), src1);
    await fs.writeFile(path.join(tmpDir, 'b.ts'), src2);

    const result1 = await enrichedRead(path.join(tmpDir, 'a.ts'), makeConfig());
    expect(result1).toContain('path=".ah-guides/shared.md"');

    const result2 = await enrichedRead(path.join(tmpDir, 'b.ts'), makeConfig());
    // Guide already tracked, should not appear again
    expect(result2).not.toContain('path=".ah-guides/shared.md"');
    expect(result2).toContain('path="b.ts"');
  });

  it('rejects paths outside allowed roots', async () => {
    await expect(enrichedRead('/etc/passwd', makeConfig())).rejects.toThrow('Path access denied');
  });
});
