/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Compact group title ladder (activity-feed-gui.md FST-B-48): the candidates
 * of a run, most detailed first, the counts last.
 */

import { describe, expect, it } from 'vitest';

import {
  commandNames,
  groupTitleLadder,
} from '@agent-harbor/webui-shared/lib/activity-feed/group-title';
import type { FeedItem } from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';

let n = 0;
const read = (path: string) =>
  ({
    id: `r${++n}`,
    kind: 'tool',
    category: 'read',
    verb: 'Read',
    title: `Read ${path}`,
    subject: path,
    fullPath: `/ws/${path}`,
    state: 'ok',
    allLines: [],
  }) as unknown as FeedItem;
const edit = (path: string) =>
  ({
    id: `e${++n}`,
    kind: 'edit',
    category: 'edit',
    verb: 'Edit',
    title: `Edit ${path}`,
    subject: path,
    diff: { path, added: 1, removed: 0, change: 'modified', lines: [] },
    state: 'ok',
    allLines: [],
  }) as unknown as FeedItem;
const run = (command: string) =>
  ({
    id: `c${++n}`,
    kind: 'command',
    category: 'command',
    verb: 'Bash',
    title: command,
    subject: command,
    command,
    state: 'ok',
    allLines: [],
  }) as unknown as FeedItem;

const texts = (members: FeedItem[]) => groupTitleLadder(members).map(c => c.text);

describe('the Compact group title ladder (FST-B-48)', () => {
  it('names a single file, then counts it (no "Read 1 file utils.rs")', () => {
    expect(texts([read('src/utils.rs')])).toEqual(['Read utils.rs', 'Read 1 file']);
  });

  it('lists files, then drops names behind +N, then counts', () => {
    expect(texts([read('src/utils.rs'), read('config.toml'), read('src/lib.rs')])).toEqual([
      'Read utils.rs, config.toml, lib.rs',
      'Read utils.rs, config.toml, +1',
      'Read utils.rs, +2',
      'Read 3 files',
    ]);
  });

  it('runs commands from the full line, to their names, to the count', () => {
    const ladder = groupTitleLadder([
      run('cargo test -p harbor-api'),
      run('rg -n TODO src | sort | head -5'),
    ]);
    expect(ladder.map(c => c.text)).toEqual([
      'Ran cargo test -p harbor-api, rg -n TODO src | sort | head -5',
      'Ran cargo test -p harbor-api, rg | sort | head',
      'Ran cargo, rg | sort | head',
      'Ran cargo, +1',
      'Ran 2 commands',
    ]);
    // The full form carries the calls: CommandLine draws them.
    expect(ladder[0]!.segments[0]!.parts.every(part => part.command !== undefined)).toBe(true);
    expect(ladder[2]!.segments[0]!.parts.some(part => part.command !== undefined)).toBe(false);
  });

  it("keeps a pipeline's full line (its pipe bytes) longest, reducing plain commands first", () => {
    const pipeline = {
      ...run('rg -n TODO src | sort'),
      pipeline: { stages: [{ op: null }, { op: '|' }], source: 'wire' },
    } as FeedItem;
    const ladder = groupTitleLadder([run('test -f CHANGELOG.md && cat CHANGELOG.md'), pipeline]);
    expect(ladder.map(c => c.text).slice(0, 2)).toEqual([
      'Ran test -f CHANGELOG.md && cat CHANGELOG.md, rg -n TODO src | sort',
      'Ran test && cat, rg -n TODO src | sort',
    ]);
    expect(ladder[1]!.segments[0]!.parts[1]!.command).toBe(pipeline);
  });

  it('names a chain by its programs and operators, past VAR=value', () => {
    expect(commandNames(run('RUST_LOG=debug ./target/bin/ah run && git status'))).toBe('ah && git');
  });

  it('combines a mixed run per kind and shrinks the longest segment first', () => {
    const ladder = texts([read('src/utils.rs'), edit('src/lib.rs'), run('cargo test')]);
    expect(ladder[0]).toBe('Read utils.rs, edited lib.rs, ran cargo test');
    expect(ladder[ladder.length - 1]).toBe('Read 1 file, edited 1 file, ran 1 command');
    // The command segment ("ran cargo test") is the longest: it shrinks first.
    expect(ladder[1]).toBe('Read utils.rs, edited lib.rs, ran cargo');
  });

  it('starts at +N when there are more files than it lists', () => {
    const many = Array.from({ length: 9 }, (_, i) => read(`f${i}.rs`));
    const ladder = texts(many);
    expect(ladder[0]).toBe('Read f0.rs, f1.rs, f2.rs, f3.rs, f4.rs, f5.rs, +3');
    expect(ladder[ladder.length - 1]).toBe('Read 9 files');
  });
});
