/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed (specs/Design-System/WebUI/activity-feed-gui.md) over
 * each scenario in each GUI style — Executive, Compact, Detailed, Full
 * (FST-B-25) — as the task page's GUI view shows it: the recorded sessions
 * (stories/fixtures/recorded; the Scenario control picks another recording)
 * and the synthetic multi-author session (stories/fixtures/synthetic). The
 * recorded sessions pass through `withProvenPipeBytes` (stories only: the
 * pipe bytes their own output proves, FST-B-53). `FeedRuns*` is the scenario
 * written for the coalescing rules. `AuthorsAndModelsTight` / `…Relaxed`
 * show the spacing setting (FST-B-52).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { FeedSpacing } from '@agent-harbor/webui-shared/components/activity-feed/types';
import {
  VERBOSITY_FOR_STYLE,
  type GuiStyle,
} from '@agent-harbor/webui-shared/lib/activity-feed/gui-style';
import type { SessionEvent } from '@agent-harbor/rest-client';

import { ActivityFeed } from './ActivityFeed';
import {
  CLAUDE_CODE_ALL_EVENTS,
  CODEX_ALL_EVENTS,
  WEBUI_FEED_COVERAGE,
  WEBUI_FEED_RUNS,
  recordedEventsWithFileEdits,
  type RecordedFixture,
} from '../../stories/fixtures/recorded';
import { withProvenPipeBytes } from '../../stories/fixtures/feed-recordings';
import { AUTHORS_AND_MODELS } from '../../stories/fixtures/synthetic/authors-and-models';
import {
  RecordedScenario,
  scenarioPicker,
  type ScenarioArgs,
} from '../../stories/pages/scenario-picker';

const meta = {
  title: 'Components/TaskDetails/ActivityFeed',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<ScenarioArgs>;

/** The feed over a session's events in a GUI style, as the task page's centre column holds it. */
function feed(
  sessionId: string,
  events: readonly unknown[],
  style: GuiStyle,
  spacing: FeedSpacing = 'comfortable',
  self?: { id?: string; name?: string },
) {
  return (
    <div class="flex h-screen w-full max-w-4xl flex-col bg-surface-page" data-testid="feed-story">
      <ActivityFeed
        sessionId={sessionId}
        sessionStatus="completed"
        initialEvents={events.map(event => ({ ...(event as SessionEvent), sessionId }))}
        initialEventsOwnerSessionId={sessionId}
        subscribeToSessionEvents={() => () => {}}
        verbosity={VERBOSITY_FOR_STYLE[style]}
        spacing={spacing}
        {...(self ? { self } : {})}
        class="min-h-0 flex-1"
      />
    </div>
  );
}

function story(initial: RecordedFixture, style: GuiStyle): Story {
  return {
    ...scenarioPicker(initial),
    render: (args: ScenarioArgs) => (
      <RecordedScenario scenario={args.scenario} initial={initial}>
        {recording =>
          feed(
            recording.meta.sessionId,
            withProvenPipeBytes(recordedEventsWithFileEdits(recording)),
            style,
          )
        }
      </RecordedScenario>
    ),
  };
}

function synthetic(style: GuiStyle, spacing: FeedSpacing = 'comfortable'): Story {
  return {
    render: () =>
      feed(
        AUTHORS_AND_MODELS.sessionId,
        AUTHORS_AND_MODELS.events,
        style,
        spacing,
        AUTHORS_AND_MODELS.self,
      ),
  };
}

export const CodexExecutive: Story = story(CODEX_ALL_EVENTS, 'executive');
export const CodexCompact: Story = story(CODEX_ALL_EVENTS, 'compact');
export const CodexDetailed: Story = story(CODEX_ALL_EVENTS, 'detailed');
export const CodexFull: Story = story(CODEX_ALL_EVENTS, 'full');

export const ClaudeCodeExecutive: Story = story(CLAUDE_CODE_ALL_EVENTS, 'executive');
export const ClaudeCodeCompact: Story = story(CLAUDE_CODE_ALL_EVENTS, 'compact');
export const ClaudeCodeDetailed: Story = story(CLAUDE_CODE_ALL_EVENTS, 'detailed');
export const ClaudeCodeFull: Story = story(CLAUDE_CODE_ALL_EVENTS, 'full');

export const FeedCoverageExecutive: Story = story(WEBUI_FEED_COVERAGE, 'executive');
export const FeedCoverageCompact: Story = story(WEBUI_FEED_COVERAGE, 'compact');
export const FeedCoverageDetailed: Story = story(WEBUI_FEED_COVERAGE, 'detailed');
export const FeedCoverageFull: Story = story(WEBUI_FEED_COVERAGE, 'full');

export const FeedRunsExecutive: Story = story(WEBUI_FEED_RUNS, 'executive');
export const FeedRunsCompact: Story = story(WEBUI_FEED_RUNS, 'compact');
export const FeedRunsDetailed: Story = story(WEBUI_FEED_RUNS, 'detailed');
export const FeedRunsFull: Story = story(WEBUI_FEED_RUNS, 'full');

export const AuthorsAndModelsExecutive: Story = synthetic('executive');
export const AuthorsAndModelsCompact: Story = synthetic('compact');
export const AuthorsAndModelsDetailed: Story = synthetic('detailed');
export const AuthorsAndModelsFull: Story = synthetic('full');
export const AuthorsAndModelsTight: Story = synthetic('compact', 'tight');
export const AuthorsAndModelsRelaxed: Story = synthetic('compact', 'relaxed');

/**
 * A long session for the feed's budget (TDP-AREQ7/25, activity-feed-gui.md
 * FST-B-55): 2,000 tool calls, a message every 10, about 4,200 events.
 */
function longSession(calls: number): unknown[] {
  const start = Date.UTC(2026, 10, 19, 10, 0, 0);
  const events: unknown[] = [{ type: 'user_input', content: 'Run every step', timestamp: start }];
  for (let i = 0; i < calls; i++) {
    const at = start + 1000 * (i + 1);
    if (i % 10 === 0)
      events.push({
        type: 'thought',
        thought: `Step ${i}: checking the next batch.`,
        timestamp: at - 1,
      });
    events.push(
      {
        type: 'tool_use',
        tool_name: 'Bash',
        tool_args: { command: `cargo test step_${i}` },
        tool_execution_id: `c${i}`,
        timestamp: at,
      },
      {
        type: 'tool_result',
        tool_name: 'Bash',
        tool_output: `test step_${i} ... ok`,
        tool_execution_id: `c${i}`,
        status: 'completed',
        timestamp: at + 20,
      },
    );
  }
  return events;
}

export const LongSessionCompact: Story = {
  render: () => feed('long-session', longSession(2000), 'compact'),
};
export const LongSessionDetailed: Story = {
  render: () => feed('long-session', longSession(2000), 'detailed'),
};
