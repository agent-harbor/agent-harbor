/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed's Compact GUI style (activity-feed-gui.md FST-B-18,
 * FST-B-39): every run of work calls by one author between two prose rows
 * is one collapsed group row — a run of several kinds, a run of one kind
 * and a run of a single call alike.
 */

import { describe, expect, it } from 'vitest';

import { DEFAULT_VERBOSITY } from '@agent-harbor/webui-shared/lib/activity-presentation';

import {
  callFailed,
  coalesceCompact,
  executiveOf,
  groupKindsOf,
  rowsFor,
  soleCallOf,
  workKindOf,
} from '@agent-harbor/webui-shared/lib/activity-feed/gui-styles';
import { AUTHORS_AND_MODELS } from '../../../stories/fixtures/synthetic/authors-and-models';
import {
  RECORDED_FIXTURES,
  recordedEventsWithFileEdits,
} from '../../../stories/fixtures/recorded/index';
import { ITEMS_VERBOSITY_FOR_STYLE } from '@agent-harbor/webui-shared/lib/activity-feed/gui-style';
import {
  toFeedItems,
  walkItems,
  type FeedItem,
} from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';

const items = () =>
  toFeedItems(AUTHORS_AND_MODELS.events, DEFAULT_VERBOSITY, {
    self: AUTHORS_AND_MODELS.self,
    live: true,
  });

const calls = (kind: string) => {
  const out: FeedItem[] = [];
  walkItems(items(), item => {
    if (workKindOf(item) === kind) out.push(item);
  });
  return out;
};

describe('Compact: one collapsed row per run of work (FST-B-39)', () => {
  it('leaves no stand-alone call and no per-kind production group at the top level', () => {
    const rows = coalesceCompact(items());
    for (const row of rows) {
      if (row.author.role === 'system') continue;
      expect(workKindOf(row), `${row.id} is a lone call`).toBeUndefined();
      if (row.kind === 'group') expect(groupKindsOf(row), `${row.id}`).toBeDefined();
    }
    expect(rows.some(row => groupKindsOf(row) !== undefined)).toBe(true);
  });

  it('makes a single read a group of one, its counts in `title` (the ladder draws it, FST-B-48)', () => {
    const read = calls('read')[0]!;
    const [row] = coalesceCompact([read]);
    expect(row!.kind).toBe('group');
    expect(row!.title).toBe('Read 1 file');
    expect(groupKindsOf(row!)).toEqual(['read']);
    expect(row!.children.map(child => child.id)).toEqual([read.id]);
  });

  it('opens a group of one straight to its call, a group of N to its rows (FST-B-39a)', () => {
    const reads = calls('read');
    const [one] = coalesceCompact([reads[0]!]);
    expect(soleCallOf(one!)?.id).toBe(reads[0]!.id);
    const b = reads.find(r => r !== reads[0] && r.author.name === reads[0]!.author.name);
    const [two] = coalesceCompact([reads[0]!, b!]);
    expect(soleCallOf(two!)).toBeUndefined();
    expect(soleCallOf(reads[0]!)).toBeUndefined();
  });

  it('draws a run of one kind the same way ("Read 2 files")', () => {
    const reads = calls('read');
    const b = reads.find(r => r !== reads[0] && r.author.name === reads[0]!.author.name);
    const [row] = coalesceCompact([reads[0]!, b!]);
    expect(row!.title).toBe('Read 2 files');
    expect(row!.children).toHaveLength(2);
  });

  it('keeps counting each kind of a mixed run in `title`', () => {
    const [row] = coalesceCompact([calls('read')[0]!, calls('command')[0]!]);
    expect(row!.title).toBe('Read 1 file, ran 1 command');
  });

  it('leaves Detailed one row per call', () => {
    const rows = rowsFor(items(), 'detailed');
    expect(rows.some(row => groupKindsOf(row) !== undefined)).toBe(false);
  });
});

describe('Executive: the summary agrees with its table (FST-B-19)', () => {
  const sessions = [
    ['authors-and-models', items()] as const,
    ...RECORDED_FIXTURES.map(
      recorded =>
        [
          recorded.meta.name,
          toFeedItems(recordedEventsWithFileEdits(recorded), ITEMS_VERBOSITY_FOR_STYLE.executive, {
            live: false,
          }),
        ] as const,
    ),
  ];
  it.each(sessions)(
    '%s: lists every failed step in the table, bold, and names it',
    (_name, list) => {
      const summaries = rowsFor(list, 'executive')
        .map(row => executiveOf(row))
        .filter(turn => turn !== undefined);
      expect(summaries.length).toBeGreaterThan(0);
      for (const turn of summaries) {
        let failed = 0;
        walkItems(turn.entries, item => {
          if (workKindOf(item) && callFailed(item)) failed++;
        });
        const markdown = turn.markdown;
        const tableFailures = markdown.split('\n').filter(line => line.includes('**✕ failed**'));
        const hasTable = markdown.includes('| --- |');
        if (hasTable) expect(tableFailures.length, markdown).toBe(Math.min(failed, 6));
        // No "passed" claim for a turn whose steps failed, no failure without its step.
        if (failed > 0) expect(markdown, markdown).toMatch(/failed/);
        else expect(markdown, markdown).not.toMatch(/failed/);
        expect(markdown, markdown).not.toMatch(/\(`[^`]{0,6}\/`\)/);
      }
    },
  );
});
