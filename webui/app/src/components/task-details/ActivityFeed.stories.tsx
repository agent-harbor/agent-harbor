/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed over each recorded session at each verbosity
 * (specs/Activity-Feed-Presentation.md, AFP-AREQ4 and AFP-AREQ6): Summary (0),
 * Default (1), Detailed (2) and Everything (3). The feed is the production
 * `ActivityTimeline` over the recording's events (stories/fixtures/recorded),
 * as the task page's GUI view shows it; the Scenario control picks another
 * recording. `FeedRuns*` is the scenario written for the coalescing rules:
 * a long run of reads, and a failure inside a run of commands.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import { ActivityTimeline } from './ActivityTimeline';
import {
  CLAUDE_CODE_ALL_EVENTS,
  CODEX_ALL_EVENTS,
  WEBUI_FEED_COVERAGE,
  WEBUI_FEED_RUNS,
  recordedEventsWithFileEdits,
  type RecordedFixture,
} from '../../stories/fixtures/recorded';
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

/** The feed over a recording at a level, as the task page's centre column holds it. */
function feed(recording: RecordedFixture, verbosity: Verbosity) {
  return (
    <div class="flex h-screen w-full max-w-4xl flex-col bg-surface-page" data-testid="feed-story">
      <ActivityTimeline
        sessionId={recording.meta.sessionId}
        sessionStatus="completed"
        initialEvents={recordedEventsWithFileEdits(recording).map(event => ({
          ...event,
          sessionId: recording.meta.sessionId,
        }))}
        initialEventsOwnerSessionId={recording.meta.sessionId}
        subscribeToSessionEvents={() => () => {}}
        verbosity={verbosity}
        class="min-h-0 flex-1"
      />
    </div>
  );
}

function story(initial: RecordedFixture, verbosity: Verbosity): Story {
  return {
    ...scenarioPicker(initial),
    render: (args: ScenarioArgs) => (
      <RecordedScenario scenario={args.scenario} initial={initial}>
        {recording => feed(recording, verbosity)}
      </RecordedScenario>
    ),
  };
}

export const CodexSummary: Story = story(CODEX_ALL_EVENTS, 0);
export const CodexDefault: Story = story(CODEX_ALL_EVENTS, 1);
export const CodexDetailed: Story = story(CODEX_ALL_EVENTS, 2);
export const CodexEverything: Story = story(CODEX_ALL_EVENTS, 3);

export const ClaudeCodeSummary: Story = story(CLAUDE_CODE_ALL_EVENTS, 0);
export const ClaudeCodeDefault: Story = story(CLAUDE_CODE_ALL_EVENTS, 1);
export const ClaudeCodeDetailed: Story = story(CLAUDE_CODE_ALL_EVENTS, 2);
export const ClaudeCodeEverything: Story = story(CLAUDE_CODE_ALL_EVENTS, 3);

export const FeedCoverageSummary: Story = story(WEBUI_FEED_COVERAGE, 0);
export const FeedCoverageDefault: Story = story(WEBUI_FEED_COVERAGE, 1);
export const FeedCoverageDetailed: Story = story(WEBUI_FEED_COVERAGE, 2);
export const FeedCoverageEverything: Story = story(WEBUI_FEED_COVERAGE, 3);

export const FeedRunsSummary: Story = story(WEBUI_FEED_RUNS, 0);
export const FeedRunsDefault: Story = story(WEBUI_FEED_RUNS, 1);
export const FeedRunsDetailed: Story = story(WEBUI_FEED_RUNS, 2);
export const FeedRunsEverything: Story = story(WEBUI_FEED_RUNS, 3);
