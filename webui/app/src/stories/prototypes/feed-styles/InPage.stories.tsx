/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feed styles inside the real task details page (feed-styles.md FST-33):
 * the production page (`page()` of the page stories: `StorybookProviders`,
 * `FakeInboxProvider`, `AppFrame`, `TaskDetailsPageView` over
 * `createTaskDetailsPageVM(createMockTaskDetailsServices(fixture))`) on a
 * recording's fixture (`recordedTaskDetailsFixture(recording, 'activity')`),
 * its feed replaced through the prototype-only `ActivityFeedOverrideContext`
 * (FST-34) by `InPageFeed`: `current` is the production feed, `chat` and
 * `document` the styles over the same recording.
 *
 * `authors-and-models` is synthetic and has no page fixture: its page is the
 * feed-coverage recording's (top bar, instruction card, changes sidebar),
 * its feed the synthetic events.
 */

import { Show } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import type { ReadOnlyActivityTimelineProps } from '../../../components/task-details/ActivityTimeline';
import { ActivityFeedOverrideContext } from '../../../components/task-details/activity-feed-override';
import { recordedTaskDetailsFixture } from '../../pages/recorded-task-details';
import { page } from '../../pages/task-details-page';
import { InPageFeed } from './InPageFeed';
import type { MarkVariant } from './marks';
import { PAGE_FIXTURES, RECORDING_IDS, type RecordingId } from './recordings';
import { FEED_STYLE_IDS, type FeedStyleId } from './styles';

interface InPageArgs {
  feedStyle: FeedStyleId;
  verbosity: Verbosity;
  recording: RecordingId;
  markVariant: MarkVariant;
}

function InPageStory(props: InPageArgs) {
  const Feed = (timeline: ReadOnlyActivityTimelineProps) => (
    <InPageFeed
      timeline={timeline}
      feedStyle={props.feedStyle}
      recording={props.recording}
      verbosity={props.verbosity}
      markVariant={props.markVariant}
    />
  );
  return (
    <ActivityFeedOverrideContext.Provider value={Feed}>
      {/* A fresh page per recording (its fixture is read once). */}
      <Show when={props.recording} keyed>
        {recording => page(recordedTaskDetailsFixture(PAGE_FIXTURES[recording], 'activity'))}
      </Show>
    </ActivityFeedOverrideContext.Provider>
  );
}

const meta = {
  title: 'Prototypes/Feed Styles/In Page',
  parameters: { layout: 'fullscreen' },
  argTypes: {
    feedStyle: {
      name: 'Feed style (prototype only)',
      control: { type: 'select' },
      options: [...FEED_STYLE_IDS],
    },
    verbosity: {
      name: 'Verbosity (chat / document)',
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
      options: [...RECORDING_IDS],
    },
  },
  args: { feedStyle: 'current', verbosity: 1, recording: 'claude-code', markVariant: 'glyph' },
  render: (args: InPageArgs) => <InPageStory {...args} />,
} satisfies Meta<InPageArgs>;

export default meta;
type Story = StoryObj<InPageArgs>;

const story = (feedStyle: FeedStyleId, recording: RecordingId): Story => ({
  args: { feedStyle, recording, verbosity: 1, markVariant: 'glyph' },
});

export const CurrentClaudeCode: Story = story('current', 'claude-code');
export const CurrentCodex: Story = story('current', 'codex');
export const CurrentFeedCoverage: Story = story('current', 'feed-coverage');
export const CurrentAuthorsAndModels: Story = story('current', 'authors-and-models');

export const ChatClaudeCode: Story = story('chat', 'claude-code');
export const ChatCodex: Story = story('chat', 'codex');
export const ChatFeedCoverage: Story = story('chat', 'feed-coverage');
export const ChatAuthorsAndModels: Story = story('chat', 'authors-and-models');

export const DocumentClaudeCode: Story = story('document', 'claude-code');
export const DocumentCodex: Story = story('document', 'codex');
export const DocumentFeedCoverage: Story = story('document', 'feed-coverage');
export const DocumentAuthorsAndModels: Story = story('document', 'authors-and-models');
