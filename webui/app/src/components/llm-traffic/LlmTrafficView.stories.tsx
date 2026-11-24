/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view (specs/LLM-Traffic-Visualizer.md § "WebUI redesign: the
 * LLM view", "Observed by"): at the centre column's width (550 px,
 * stacked) and a wide one (1100 px, side by side), over a recorded run served
 * by the stand-ins; and the states a recording cannot show, derived from it
 * (`stand-ins/llm-traffic-scenarios.ts`): an overloaded call and its retry, a partial call,
 * a 500 KB request body, a live session, and the provider's prompt cache at
 * work (LTV-AREQ10: the stacked prompt bars, the savings, the Cost section,
 * the cached-prefix divider).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { JSX } from 'solid-js';

import { CLAUDE_CODE_ALL_EVENTS, CODEX_ALL_EVENTS } from '../../stories/fixtures/recorded';
import type { RecordedFixture } from '../../stories/fixtures/recorded';
import {
  RecordedScenario,
  scenarioPicker,
  type ScenarioArgs,
} from '../../stories/pages/scenario-picker';
import { createStandInLlmTraffic } from '../../stand-ins/task-details';
import {
  createLlmTrafficPageVM,
  createMemoryTrafficStateStore,
} from '../../viewmodel/llm-traffic-page-vm';
import type { LlmTrafficServices } from './llm-traffic-services';
import { LlmTrafficPanel } from './LlmTrafficPanel';
import {
  liveTrafficServices,
  withLargeBody,
  withOverloadedCall,
  withPartialCall,
  withProviderCache,
  type TrafficScenario,
} from '../../stand-ins/llm-traffic-scenarios';

const meta = {
  title: 'Components/LlmTraffic/RawLlmView',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<ScenarioArgs>;

function trafficOf(recording: RecordedFixture): TrafficScenario {
  return { list: recording.trafficList, exchanges: recording.trafficExchanges };
}

/** The view in a box of the given width, as the task page's centre column holds it. */
function Frame(props: {
  width: number;
  services: LlmTrafficServices;
  sessionId: string;
  query?: string;
  selected?: string;
}): JSX.Element {
  const store = createMemoryTrafficStateStore();
  store.write({ query: props.query ?? '', selected: props.selected });
  const vm = createLlmTrafficPageVM(props.services, () => props.sessionId, store);
  return (
    <div class="bg-surface-page p-4">
      <div
        class="overflow-hidden rounded border border-bdr-subtle"
        style={{ width: `${props.width}px`, height: '780px' }}
        data-testid="raw-llm-frame"
      >
        <LlmTrafficPanel vm={vm} onGui={() => undefined} onTui={() => undefined} />
      </div>
    </div>
  );
}

function view(
  recording: RecordedFixture,
  width: number,
  change: (t: TrafficScenario) => TrafficScenario = t => t,
  extra: { query?: string; selected?: (t: TrafficScenario) => string | undefined } = {},
) {
  const traffic = change(trafficOf(recording));
  return (
    <Frame
      width={width}
      sessionId={recording.meta.sessionId}
      services={createStandInLlmTraffic(traffic)}
      {...(extra.query ? { query: extra.query } : {})}
      {...(extra.selected?.(traffic) ? { selected: extra.selected(traffic)! } : {})}
    />
  );
}

/** The usual centre column: the list on top, the detail below. */
export const Narrow550: Story = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => view(recording, 550)}
    </RecordedScenario>
  ),
};

/** A wide container: side by side. */
export const Wide1100: Story = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => view(recording, 1100)}
    </RecordedScenario>
  ),
};

/** Codex at the centre column's width. */
export const CodexNarrow550: Story = {
  ...scenarioPicker(CODEX_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CODEX_ALL_EVENTS}>
      {recording => view(recording, 550)}
    </RecordedScenario>
  ),
};

const overloadedId = (t: TrafficScenario) => t.list.exchanges.find(s => s.state === 'error')?.id;

/** An overloaded call (danger tint) and its retry; a call that lost a chunk (warning tint). */
export const ErrorAndPartialRows: Story = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording =>
        view(recording, 550, t => withPartialCall(withOverloadedCall(t)), {
          selected: overloadedId,
        })
      }
    </RecordedScenario>
  ),
};

/** The errors chip: the filter is also an aggregation. */
export const ErrorsOnly: Story = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording =>
        view(recording, 1100, t => withPartialCall(withOverloadedCall(t)), {
          query: '!error,partial',
        })
      }
    </RecordedScenario>
  ),
};

/** A filter that matches nothing says which and offers Clear filter. */
export const EmptyAfterFilter: Story = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => view(recording, 550, t => t, { query: '!error tool:Bash' })}
    </RecordedScenario>
  ),
};

const largeId = (t: TrafficScenario) =>
  [...t.list.exchanges].sort((a, b) => b.requestBytes - a.requestBytes)[0]?.id;

/** A 500 KB request body: the Turn tab stays small; the Request tab uses the line viewer. */
export const LargeBody500Kb: Story = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => view(recording, 1100, t => withLargeBody(t), { selected: largeId })}
    </RecordedScenario>
  ),
};

const lastMainId = (t: TrafficScenario) => {
  const main = t.list.threads.find(thread => thread.kind === 'main')?.id;
  return [...t.list.exchanges]
    .filter(s => s.threadId === main && s.inference)
    .sort((a, b) => (b.startedAtMs ?? 0) - (a.startedAtMs ?? 0))[0]?.id;
};

/**
 * Anthropic's prompt cache (a recording given realistic cache usage): stacked
 * prompt bars (read, write, uncached), the savings in the footer, and on the
 * selected exchange the Cost section (Timing) and the cached prefix
 * (Conversation).
 */
export const ProviderCacheAnthropic: Story = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => view(recording, 1100, withProviderCache, { selected: lastMainId })}
    </RecordedScenario>
  ),
};

/** OpenAI's prompt cache: the leading `cached_tokens` of each prompt, no writes. */
export const ProviderCacheOpenAI: Story = {
  ...scenarioPicker(CODEX_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CODEX_ALL_EVENTS}>
      {recording => view(recording, 1100, withProviderCache, { selected: lastMainId })}
    </RecordedScenario>
  ),
};

/** A live session: exchanges arrive one by one, the newest followed; the last is in flight. */
export const LiveSession: Story = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: args => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => {
        const traffic = trafficOf(recording);
        return (
          <Frame
            width={550}
            sessionId={recording.meta.sessionId}
            services={liveTrafficServices(createStandInLlmTraffic(traffic), traffic)}
          />
        );
      }}
    </RecordedScenario>
  ),
};

/** The list could not be read: the message and Retry. */
export const LoadError: Story = {
  render: () => (
    <Frame
      width={550}
      sessionId="fixture-unreadable"
      services={{
        ...createStandInLlmTraffic(undefined),
        getLlmTraffic: () =>
          Promise.reject(new Error('the server answered 503 Service Unavailable')),
      }}
    />
  ),
};

/** Nothing captured: the availability's explanation. */
export const NothingCaptured: Story = {
  render: () => (
    <Frame width={550} sessionId="fixture-empty" services={createStandInLlmTraffic(undefined)} />
  ),
};
