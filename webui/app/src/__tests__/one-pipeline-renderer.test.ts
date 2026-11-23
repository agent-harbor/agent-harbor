/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FST-B-32 (feed-styles.md §R4.12): one pipeline renderer, one byte format.
 * Every command line — production's RanCard, the chat prototype, any story —
 * is webui-shared's `CommandLine` (cards/CommandLine.tsx), and every byte
 * count is `formatBytes` of webui-shared lib/pipe-bytes.ts. This test fails
 * when a second implementation appears in webui/app/src or webui/shared/src:
 *  - a file other than pipe-bytes.ts defining a `format…Bytes` function (or
 *    the old `formatPipeCount`);
 *  - a file other than CommandLine.tsx rendering a pipe byte counter
 *    (`data-pipe-bytes`) or the old `1.2K` labels of the doubled pipes;
 *  - a story or prototype that tokenizes shell commands itself instead of
 *    rendering them through `CommandLine`;
 *  - the removed prototype renderers coming back.
 */

import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

const APP_SRC = resolve(process.cwd(), 'src');
const SHARED_SRC = resolve(process.cwd(), '../shared/src');
const WEBUI = resolve(process.cwd(), '..');

const COMMAND_LINE = 'shared/src/components/task-details/cards/CommandLine.tsx';
const PIPE_BYTES = 'shared/src/lib/pipe-bytes.ts';
const PROTOTYPE = 'app/src/stories/prototypes/feed-styles';

/** Source files (not tests) under a directory. */
function sources(dir: string): string[] {
  const out: string[] = [];
  for (const name of readdirSync(dir)) {
    if (name === 'node_modules' || name === 'dist') continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) out.push(...sources(path));
    else if (/\.(ts|tsx)$/.test(name) && !/\.test\.tsx?$/.test(name) && !/\.d\.ts$/.test(name))
      out.push(path);
  }
  return out;
}

const files = [...sources(APP_SRC), ...sources(SHARED_SRC)].map(path => ({
  path: relative(WEBUI, path),
  text: readFileSync(path, 'utf8'),
}));

/** Files whose text matches `pattern`, minus the allowed ones. */
function offenders(pattern: RegExp, allowed: string[] = []): string[] {
  return files
    .filter(file => !allowed.includes(file.path) && pattern.test(file.text))
    .map(file => file.path);
}

describe('FST-B-32: one pipeline renderer, one byte format', () => {
  it('scans both packages', () => {
    expect(files.some(file => file.path === COMMAND_LINE)).toBe(true);
    expect(files.some(file => file.path === PIPE_BYTES)).toBe(true);
  });

  it('defines a byte formatter only in pipe-bytes.ts', () => {
    const definition =
      /(?:function\s+format\w*Bytes\b|(?:const|let)\s+format\w*Bytes\s*=|function\s+formatPipeCount\b)/;
    expect(offenders(definition, [PIPE_BYTES])).toEqual([]);
  });

  it('renders pipe byte counters only in CommandLine.tsx', () => {
    expect(offenders(/data-pipe-bytes/, [COMMAND_LINE])).toEqual([]);
    // The superseded `1.2K` / `3.4M` counter labels (the doubled-pipe grammar), anywhere.
    expect(offenders(/1024\)?\)\.toFixed\(\d\)\}[KM]`/)).toEqual([]);
  });

  it('tokenizes shell commands only in the shared line and its highlighter', () => {
    expect(
      offenders(/\btokenizeCommand\s*\(/, [
        COMMAND_LINE,
        'shared/src/utils/commandSyntaxHighlight.tsx',
      ]),
    ).toEqual([]);
  });

  it('the prototype draws commands through the shared CommandLine', () => {
    for (const gone of ['PipelineLine.tsx', 'PipelineView.tsx', 'pipeline-line.css']) {
      expect(existsSync(join(WEBUI, PROTOTYPE, gone)), `${gone} is back`).toBe(false);
    }
    for (const user of ['Chat.tsx', 'StagePanel.tsx']) {
      const text = readFileSync(join(WEBUI, PROTOTYPE, user), 'utf8');
      expect(text, user).toMatch(
        /import\s*\{[^}]*\bCommandLine\b[^}]*\}\s*from\s*'@agent-harbor\/webui-shared\/components\/task-details\/cards\/RanCard'/,
      );
      expect(text, user).toMatch(/<CommandLine\b/);
    }
  });
});
