/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sessions the activity feed's stories render (activity-feed-gui.md FST-15/33):
 * the three recordings of the activity-feed brief and the synthetic
 * multi-author `authors-and-models`, as the events `toFeedItems` reads (wire
 * events with the feed's file edits).
 */

import {
  CLAUDE_CODE_ALL_EVENTS,
  CODEX_ALL_EVENTS,
  WEBUI_FEED_COVERAGE,
  recordedEventsWithFileEdits,
  recordedModel,
  type RecordedFixture,
} from './recorded';
import { AUTHORS_AND_MODELS } from './synthetic/authors-and-models';
import type { FeedOptions } from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';
import type { FeedSource } from '@agent-harbor/webui-shared/components/activity-feed/types';

export type RecordingId = 'claude-code' | 'codex' | 'feed-coverage' | 'authors-and-models';

export const RECORDING_IDS: readonly RecordingId[] = [
  'claude-code',
  'codex',
  'feed-coverage',
  'authors-and-models',
];

export interface Recording extends FeedSource {
  options: FeedOptions;
}

/**
 * The pipe bytes a recorded pipeline's own output proves (FST-B-53). The
 * recorder does not capture per-stage byte counts for an agent's shell
 * calls (no `pipeline_stages` on the wire events), so the feed has no
 * inlay hints for them. A `… | sort | uniq -c` tail is the exception: its
 * recorded output gives back exactly what `uniq -c` read (each line
 * repeated its count times), which is also what `sort` read. Those two
 * pipes get their exact byte counts (and their text, for the inspector);
 * every other pipe stays unknown, and nothing else is invented (FST-28).
 */
export function withProvenPipeBytes(events: readonly unknown[]): unknown[] {
  const results = new Map<string, string>();
  for (const raw of events) {
    const e = raw as Record<string, unknown>;
    if (e['type'] === 'tool_result' && typeof e['tool_output'] === 'string') {
      results.set(String(e['tool_execution_id']), e['tool_output']);
    }
  }
  return events.map(raw => {
    const e = raw as Record<string, unknown>;
    const command = (e['tool_args'] as Record<string, unknown> | undefined)?.['command'];
    if (e['type'] !== 'tool_use' || typeof command !== 'string') return raw;
    const stages = command.split('|').map(part => part.trim());
    if (stages.length < 3 || command.includes('&&') || command.includes('||')) return raw;
    if (
      !/^sort\b/.test(stages[stages.length - 2]!) ||
      !/^uniq -c$/.test(stages[stages.length - 1]!)
    )
      return raw;
    const output = results.get(String(e['tool_execution_id'])) ?? '';
    const counted = output
      .split('\n')
      .filter(Boolean)
      .map(line => /^\s*(\d+) (.*)$/.exec(line));
    if (counted.length === 0 || counted.some(m => !m)) return raw;
    const sorted = counted.map(m => `${m![2]}\n`.repeat(Number(m![1]))).join('');
    const bytes = new TextEncoder().encode(sorted).length;
    const known = (i: number) => i === stages.length - 3 || i === stages.length - 2;
    return {
      ...e,
      pipeline_stages: stages.map((stage, i) => ({
        command: stage,
        exit_code: null,
        output_bytes: known(i) ? bytes : null,
        skipped: false,
        ...(known(i) ? { stdout: sorted } : {}),
      })),
    };
  });
}

function fromRecorded(recorded: RecordedFixture): () => Recording {
  return () => ({
    sessionId: recorded.meta.sessionId,
    events: withProvenPipeBytes(recordedEventsWithFileEdits(recorded)),
    agentModel: recordedModel(recorded),
    options: {},
  });
}

export const RECORDINGS: Record<RecordingId, () => Recording> = {
  'claude-code': fromRecorded(CLAUDE_CODE_ALL_EVENTS),
  codex: fromRecorded(CODEX_ALL_EVENTS),
  'feed-coverage': fromRecorded(WEBUI_FEED_COVERAGE),
  'authors-and-models': () => ({
    sessionId: AUTHORS_AND_MODELS.sessionId,
    events: AUTHORS_AND_MODELS.events,
    agentModel: AUTHORS_AND_MODELS.model,
    // Live: the release build at the end is still running (FST-B-23).
    options: { self: AUTHORS_AND_MODELS.self, live: true },
  }),
};

/**
 * The recorded fixture whose task page frames a recording's feed (In Page
 * stories): its own; for the synthetic `authors-and-models`, the
 * feed-coverage page (the chrome only; the feed shows the synthetic events).
 */
export const PAGE_FIXTURES: Record<RecordingId, RecordedFixture> = {
  'claude-code': CLAUDE_CODE_ALL_EVENTS,
  codex: CODEX_ALL_EVENTS,
  'feed-coverage': WEBUI_FEED_COVERAGE,
  'authors-and-models': WEBUI_FEED_COVERAGE,
};
