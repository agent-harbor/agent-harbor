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
 * (FST-34) by `InPageFeed`: `current` is the production feed, `chat` the
 * style over the same recording.
 *
 * In the chat stories the view switch's GUI choice is the `[GUI [E]]`
 * control (FST-B-25, GuiStyleControl.tsx, through the prototype-only
 * `GuiChoiceTriggerOverrideContext`); its style (arg `guiStyle`, then the
 * popup) drives the chat feed.
 *
 * `authors-and-models` is synthetic and has no page fixture: its page is the
 * feed-coverage recording's (top bar, instruction card, changes sidebar),
 * its feed the synthetic events.
 */

import { Show, createEffect, createSignal, on } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { FeedbackResponseItem } from '@agent-harbor/rest-client';
import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import type { ReadOnlyActivityTimelineProps } from '../../../components/task-details/ActivityTimeline';
import {
  ActivityFeedOverrideContext,
  GuiChoiceTriggerOverrideContext,
} from '../../../components/task-details/activity-feed-override';
import { recordedTaskDetailsFixture } from '../../pages/recorded-task-details';
import type { TaskDetailsFixture } from '../../pages/task-details-mock-services';
import { page } from '../../pages/task-details-page';
import { GUI_STYLE_IDS, GUI_STYLES, type GuiStyle } from './gui-style';
import { guiStyleTrigger } from './GuiStyleControl';
import { InPageFeed } from './InPageFeed';
import type { MarkVariant } from './marks';
import { PAGE_FIXTURES, RECORDING_IDS, type RecordingId } from './recordings';
import {
  FEED_SPACINGS,
  FEED_STYLE_IDS,
  TIME_VARIANTS,
  type FeedSpacing,
  type FeedStyleId,
  type TimeVariant,
} from './styles';

interface InPageArgs {
  feedStyle: FeedStyleId;
  verbosity: Verbosity;
  recording: RecordingId;
  markVariant: MarkVariant;
  /** The chat stories' initial GUI style (FST-B-25); the popup changes it. */
  guiStyle: GuiStyle;
  /** The chat style's time / avatar treatment (FST-B-36/37). */
  timeVariant: TimeVariant;
  /**
   * FST-B-52: the current GUI style's spacing — in production the personal
   * setting `ui.activity.styles.<style>.spacing` (ETS-AREQ16), which has no
   * store yet; the story arg stands in for it.
   */
  spacing: FeedSpacing;
}

function InPageStory(props: InPageArgs) {
  const [guiStyle, setGuiStyle] = createSignal<GuiStyle>(props.guiStyle);
  createEffect(on(() => props.guiStyle, setGuiStyle, { defer: true }));
  const trigger = guiStyleTrigger({ style: guiStyle, setStyle: setGuiStyle });
  const chat = () => props.feedStyle === 'chat';
  const Feed = (timeline: ReadOnlyActivityTimelineProps) => (
    <InPageFeed
      timeline={timeline}
      feedStyle={props.feedStyle}
      recording={props.recording}
      verbosity={props.verbosity}
      markVariant={props.markVariant}
      guiStyle={chat() ? guiStyle() : undefined}
      timeVariant={props.timeVariant}
      spacing={props.spacing}
    />
  );
  return (
    <ActivityFeedOverrideContext.Provider value={Feed}>
      {/* A fresh page per recording and per chat / not chat (its fixture
          and the GUI choice's trigger are read once). */}
      <Show when={`${props.recording}|${chat()}`} keyed>
        {_ => (
          <GuiChoiceTriggerOverrideContext.Provider value={chat() ? trigger : undefined}>
            {page(pageFixture(props.recording, chat()))}
          </GuiChoiceTriggerOverrideContext.Provider>
        )}
      </Show>
    </ActivityFeedOverrideContext.Provider>
  );
}

/**
 * The page's fixture. In the chat stories of `authors-and-models` the page
 * also has the session's open question (the synthetic `fx-q-release`) as an
 * outstanding feedback request, so its row is pinned at the top of the
 * centre column (TDP-AREQ22) above the sticky user message (FST-B-30).
 */
function pageFixture(recording: RecordingId, chat: boolean): TaskDetailsFixture {
  const fixture = recordedTaskDetailsFixture(PAGE_FIXTURES[recording], 'activity');
  if (!chat || recording !== 'authors-and-models') return fixture;
  const feedback = [
    {
      id: 'fx-q-release',
      taskId: fixture.taskId,
      sessionId: fixture.session.id,
      type: 'options',
      question: 'Tag v0.4.0 now, or wait for the next batch of changes?',
      options: [
        { id: 'tag', label: 'Tag v0.4.0 now' },
        { id: 'wait', label: 'Wait for the next batch' },
      ],
      status: 'pending',
    },
  ] as FeedbackResponseItem[];
  return { ...fixture, feedback };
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
      name: 'Verbosity (chat)',
      control: {
        type: 'inline-radio',
        labels: { 0: 'Summary', 1: 'Default', 2: 'Detailed', 3: 'Everything' },
      },
      options: [0, 1, 2, 3],
    },
    guiStyle: {
      name: 'GUI style (chat; FST-B-25)',
      control: {
        type: 'inline-radio',
        labels: Object.fromEntries(GUI_STYLE_IDS.map(id => [id, GUI_STYLES[id].label])),
      },
      options: [...GUI_STYLE_IDS],
    },
    timeVariant: {
      name: 'Times and avatars (chat; FST-B-36/37)',
      control: {
        type: 'inline-radio',
        labels: {
          t1: 'T1 hover chip + run header',
          t2: 'T2 avatar slot',
          t3: 'T3 time dividers',
          t4: 'T4 inline',
        },
      },
      options: [...TIME_VARIANTS],
    },
    spacing: {
      name: 'Spacing (this GUI style; FST-B-52)',
      control: {
        type: 'inline-radio',
        labels: { tight: 'Tight', comfortable: 'Comfortable', relaxed: 'Relaxed' },
      },
      options: [...FEED_SPACINGS],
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
  args: {
    feedStyle: 'current',
    verbosity: 1,
    recording: 'claude-code',
    markVariant: 'glyph',
    guiStyle: 'compact',
    timeVariant: 't1',
    spacing: 'comfortable',
  },
  render: (args: InPageArgs) => <InPageStory {...args} />,
} satisfies Meta<InPageArgs>;

export default meta;
type Story = StoryObj<InPageArgs>;

const story = (
  feedStyle: FeedStyleId,
  recording: RecordingId,
  guiStyle: GuiStyle = 'compact',
  timeVariant: TimeVariant = 't1',
  spacing: FeedSpacing = 'comfortable',
): Story => ({
  args: {
    feedStyle,
    recording,
    verbosity: 1,
    markVariant: 'glyph',
    guiStyle,
    timeVariant,
    spacing,
  },
});

export const CurrentClaudeCode: Story = story('current', 'claude-code');
export const CurrentCodex: Story = story('current', 'codex');
export const CurrentFeedCoverage: Story = story('current', 'feed-coverage');
export const CurrentAuthorsAndModels: Story = story('current', 'authors-and-models');

export const ChatClaudeCode: Story = story('chat', 'claude-code');
export const ChatCodex: Story = story('chat', 'codex');
export const ChatFeedCoverage: Story = story('chat', 'feed-coverage');
export const ChatAuthorsAndModels: Story = story('chat', 'authors-and-models');
/** The multi-author session in the other GUI styles (FST-B-25; captures). */
export const ChatAuthorsAndModelsExecutive: Story = story(
  'chat',
  'authors-and-models',
  'executive',
);
export const ChatAuthorsAndModelsDetailed: Story = story('chat', 'authors-and-models', 'detailed');
export const ChatAuthorsAndModelsFull: Story = story('chat', 'authors-and-models', 'full');

/*
 * FST-B-36/37: the chat style's four time / avatar treatments (the stories
 * above are T1). Ids `…--chat-<recording>-t2` etc.
 */
export const ChatAuthorsAndModelsT2: Story = story('chat', 'authors-and-models', 'compact', 't2');
export const ChatAuthorsAndModelsT3: Story = story('chat', 'authors-and-models', 'compact', 't3');
export const ChatAuthorsAndModelsT4: Story = story('chat', 'authors-and-models', 'compact', 't4');
export const ChatCodexT2: Story = story('chat', 'codex', 'compact', 't2');
export const ChatCodexT3: Story = story('chat', 'codex', 'compact', 't3');
export const ChatCodexT4: Story = story('chat', 'codex', 'compact', 't4');
export const ChatClaudeCodeT2: Story = story('chat', 'claude-code', 'compact', 't2');
export const ChatClaudeCodeT3: Story = story('chat', 'claude-code', 'compact', 't3');
export const ChatClaudeCodeT4: Story = story('chat', 'claude-code', 'compact', 't4');

/* FST-B-52: the spacing knob's three settings on the multi-author session (Compact). */
export const ChatAuthorsAndModelsTight: Story = story(
  'chat',
  'authors-and-models',
  'compact',
  't1',
  'tight',
);
export const ChatAuthorsAndModelsRelaxed: Story = story(
  'chat',
  'authors-and-models',
  'compact',
  't1',
  'relaxed',
);
