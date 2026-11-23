/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FST-B-53: the feed-coverage scenario's pipeline shows its pipe-byte inlay
 * hints. The recording has no per-stage byte counts; `withProvenPipeBytes`
 * recovers the two its `| sort | uniq -c` output proves, and the chat feed
 * draws them through production's CommandLine (in the group title's full
 * form and in the opened group's command row).
 */

import { cleanup, render } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { ChatFeed } from '../Chat';
import { RECORDINGS } from '../recordings';
import { toFeedItems, walkItems, type FeedItem } from '../model';
import { createExpansion } from '../useExpansion';

afterEach(cleanup);

describe('the feed-coverage pipeline has its pipe bytes (FST-B-53)', () => {
  const recording = RECORDINGS['feed-coverage']();
  const items = toFeedItems(recording.events, 1, recording.options);

  it('recovers the bytes its output proves, and only those', () => {
    const pipelines: FeedItem[] = [];
    walkItems(items, item => {
      if (item.pipeline?.stages.some(stage => stage.op === '|')) pipelines.push(item);
    });
    const known = pipelines.flatMap(p => p.pipeline!.stages.map(stage => stage.outputBytes));
    expect(known.filter(bytes => bytes !== null).length).toBeGreaterThanOrEqual(2);
    // The first stage's output (grep's) is not proven by anything: unknown.
    expect(pipelines[0]!.pipeline!.stages[0]!.outputBytes).toBeNull();
  });

  it('renders data-pipe-bytes in the feed (title and opened group)', () => {
    const expansion = createExpansion();
    const { container } = render(() => (
      <ChatFeed
        items={items}
        verbosity={1}
        expansion={expansion}
        source={recording}
        guiStyle="compact"
      />
    ));
    expect(container.querySelector('.cr-fit-shown [data-pipe-bytes]')).toBeTruthy();
    const group = [...container.querySelectorAll<HTMLElement>('[data-group-title]')].find(title =>
      title.textContent?.includes('uniq'),
    )!;
    const row = group.closest<HTMLElement>('[data-feed-row]')!;
    expansion.toggle(row.getAttribute('data-row-id')!);
    expect(row.querySelector('.cr-members [data-pipe-bytes]')).toBeTruthy();
  });
});
