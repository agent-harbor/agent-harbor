/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The alternative feed styles (specs/Design-System/WebUI/feed-styles.md),
 * prototype-only: each style over each reference recording, in the task
 * page's feed column (FST-15). `feedStyle` switches the renderer (`current`
 * is the production `ActivityTimeline`), `verbosity` the level (AFP-AREQ4),
 * `recording` the session: the three recordings of the activity-feed brief
 * and the synthetic multi-author `authors-and-models`.
 */

import { Show, createMemo } from 'solid-js';
import { Dynamic } from 'solid-js/web';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import {
  CLAUDE_CODE_ALL_EVENTS,
  CODEX_ALL_EVENTS,
  WEBUI_FEED_COVERAGE,
  recordedEventsWithFileEdits,
  recordedModel,
  type RecordedFixture,
} from '../../fixtures/recorded';
import { AUTHORS_AND_MODELS } from './fixtures';
import { Frame } from './Frame';
import { MarkVariantContext, type MarkVariant } from './marks';
import { toFeedItems, type FeedOptions } from './model';
import { FEED_STYLES, FEED_STYLE_IDS, type FeedSource, type FeedStyleId } from './styles';
import { createExpansion } from './useExpansion';

export type RecordingId = 'claude-code' | 'codex' | 'feed-coverage' | 'authors-and-models';

interface Recording extends FeedSource {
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

const RECORDINGS: Record<RecordingId, () => Recording> = {
  'claude-code': fromRecorded(CLAUDE_CODE_ALL_EVENTS),
  codex: fromRecorded(CODEX_ALL_EVENTS),
  'feed-coverage': fromRecorded(WEBUI_FEED_COVERAGE),
  'authors-and-models': () => ({
    sessionId: AUTHORS_AND_MODELS.sessionId,
    events: AUTHORS_AND_MODELS.events,
    agentModel: AUTHORS_AND_MODELS.model,
    options: { self: AUTHORS_AND_MODELS.self },
  }),
};

interface FeedStylesArgs {
  feedStyle: FeedStyleId;
  verbosity: Verbosity;
  recording: RecordingId;
  markVariant: MarkVariant;
}

function FeedStylesStory(props: FeedStylesArgs) {
  const recording = createMemo(() => RECORDINGS[props.recording]());
  const verbosity = () => Number(props.verbosity) as Verbosity;
  const items = createMemo(() => toFeedItems(recording().events, verbosity(), recording().options));
  // A fresh expansion state for each style, recording and level.
  const key = () => `${props.feedStyle}|${props.recording}|${verbosity()}|${props.markVariant}`;
  return (
    <Frame feedStyle={props.feedStyle}>
      <MarkVariantContext.Provider value={props.markVariant}>
        <Show when={key()} keyed>
          {_ => {
            // Created once per key: a prop expression would build a fresh state on every read.
            const expansion = createExpansion();
            return (
              <Dynamic
                component={FEED_STYLES[props.feedStyle].render}
                items={items()}
                verbosity={verbosity()}
                expansion={expansion}
                source={recording()}
              />
            );
          }}
        </Show>
      </MarkVariantContext.Provider>
    </Frame>
  );
}

const meta = {
  title: 'Prototypes/Feed Styles',
  parameters: { layout: 'fullscreen' },
  argTypes: {
    feedStyle: {
      name: 'Feed style (prototype only)',
      control: { type: 'select' },
      options: [...FEED_STYLE_IDS],
    },
    verbosity: {
      name: 'Verbosity',
      control: {
        type: 'inline-radio',
        labels: { 0: 'Summary', 1: 'Default', 2: 'Detailed', 3: 'Everything' },
      },
      options: [0, 1, 2, 3],
    },
    markVariant: {
      name: 'Model mark (FST-7)',
      control: { type: 'inline-radio' },
      options: ['glyph', 'logo'],
    },
    recording: {
      name: 'Recording',
      control: { type: 'select' },
      options: Object.keys(RECORDINGS),
    },
  },
  args: { feedStyle: 'current', verbosity: 1, recording: 'claude-code', markVariant: 'glyph' },
  render: (args: FeedStylesArgs) => <FeedStylesStory {...args} />,
} satisfies Meta<FeedStylesArgs>;

export default meta;
type Story = StoryObj<FeedStylesArgs>;

const story = (feedStyle: FeedStyleId, recording: RecordingId): Story => ({
  args: { feedStyle, recording, verbosity: 1, markVariant: 'glyph' },
});

export const CurrentClaudeCode: Story = story('current', 'claude-code');
export const CurrentCodex: Story = story('current', 'codex');
export const CurrentFeedCoverage: Story = story('current', 'feed-coverage');
export const CurrentAuthorsAndModels: Story = story('current', 'authors-and-models');

export const CompactLogClaudeCode: Story = story('compact-log', 'claude-code');
export const CompactLogCodex: Story = story('compact-log', 'codex');
export const CompactLogFeedCoverage: Story = story('compact-log', 'feed-coverage');
export const CompactLogAuthorsAndModels: Story = story('compact-log', 'authors-and-models');

export const ChatClaudeCode: Story = story('chat', 'claude-code');
export const ChatCodex: Story = story('chat', 'codex');
export const ChatFeedCoverage: Story = story('chat', 'feed-coverage');
export const ChatAuthorsAndModels: Story = story('chat', 'authors-and-models');

export const DocumentClaudeCode: Story = story('document', 'claude-code');
export const DocumentCodex: Story = story('document', 'codex');
export const DocumentFeedCoverage: Story = story('document', 'feed-coverage');
export const DocumentAuthorsAndModels: Story = story('document', 'authors-and-models');
