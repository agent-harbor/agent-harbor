/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sessions the feed-style prototypes render (feed-styles.md FST-15/33):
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
} from '../../fixtures/recorded';
import { AUTHORS_AND_MODELS } from './fixtures';
import type { FeedOptions } from './model';
import type { FeedSource } from './styles';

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

function fromRecorded(recorded: RecordedFixture): () => Recording {
  return () => ({
    sessionId: recorded.meta.sessionId,
    events: recordedEventsWithFileEdits(recorded),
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
