/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The GUI feed over the recorded sessions (specs/Activity-Feed-Presentation.md,
 * AFP-AREQ5 and AFP-AREQ6): what a reader sees of the recordings the stand-ins
 * replay, row by row, for the faults the recordings showed. The agent's own
 * messages are agent rows that name the model; only reasoning is a thought,
 * and a thought is a one-line stub at the default level.
 */

import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';
import { modelDisplayName } from '@agent-harbor/webui-shared/lib/model-display-name';

import { ActivityTimeline } from '../ActivityTimeline';
import type { SessionEvent } from '~/lib/api';
import {
  CLAUDE_CODE_ALL_EVENTS,
  CODEX_ALL_EVENTS,
  recordedEventsWithFileEdits,
  recordedModel,
  type RecordedFixture,
} from '../../../stories/fixtures/recorded';

function feed(recording: RecordedFixture, events: SessionEvent[], verbosity: Verbosity) {
  return render(() => (
    <div style={{ height: '600px' }}>
      <ActivityTimeline
        sessionId={recording.meta.sessionId}
        sessionStatus="completed"
        initialEvents={events.map(event => ({ ...event, sessionId: recording.meta.sessionId }))}
        initialEventsOwnerSessionId={recording.meta.sessionId}
        subscribeToSessionEvents={() => () => {}}
        verbosity={verbosity}
      />
    </div>
  ));
}

type Wire = { type?: string; reasoning?: unknown };

/** The recording's events up to and including the first that `match` accepts. */
function upTo(recording: RecordedFixture, match: (event: Wire) => boolean): SessionEvent[] {
  const events = recordedEventsWithFileEdits(recording);
  const index = events.findIndex(event => match(event as Wire));
  expect(index).toBeGreaterThanOrEqual(0);
  return events.slice(0, index + 1);
}

const isMessage = (event: Wire) => event.type === 'thought' && !event.reasoning;
const isReasoning = (event: Wire) => event.type === 'thought' && Boolean(event.reasoning);

describe('afp_areq5 the agent messages of the recordings are agent rows', () => {
  afterEach(() => cleanup());

  for (const recording of [CODEX_ALL_EVENTS, CLAUDE_CODE_ALL_EVENTS]) {
    it(`${recording.meta.name}: the agent's message is headed by the model's name`, async () => {
      const events = upTo(recording, isMessage);
      // The model serving the session then: the latest one its events named.
      const named = events
        .map(event => {
          const e = event as { model?: unknown; kind?: unknown; payload?: { model?: unknown } };
          return modelDisplayName(
            typeof e.model === 'string'
              ? e.model
              : e.kind === 'model_selected'
                ? String(e.payload?.model ?? '')
                : '',
          );
        })
        .filter(Boolean);
      const model = named.pop() ?? modelDisplayName(recordedModel(recording));
      expect(model).not.toBe('');
      expect(model).not.toMatch(/^Claude |\d \d/); // a name, not a cased id
      const { container } = feed(recording, events, 1);
      await waitFor(() =>
        expect(container.querySelector('[data-card-type="thought"]')).toBeTruthy(),
      );
      const card = [
        ...container.querySelectorAll<HTMLElement>('[data-card-type="thought"]'),
      ].pop()!;
      expect(card.querySelector('[data-testid="card-sender"]')?.textContent).toBe(model);
      expect(card.textContent).not.toContain('Thinking');
      expect(card.textContent?.toLowerCase()).not.toContain('thinking');
    });
  }

  it("claude_code_all_events: the agent's reasoning is a one-line stub at the default level", async () => {
    const events = upTo(CLAUDE_CODE_ALL_EVENTS, isReasoning);
    const { container } = feed(CLAUDE_CODE_ALL_EVENTS, events, 1);
    await waitFor(() =>
      expect(container.querySelector('[data-testid="activity-compact-row"]')).toBeTruthy(),
    );
    const stub = container.querySelector<HTMLElement>('[data-testid="activity-compact-row"]')!;
    expect(stub.textContent).toContain('✻');
    expect(stub.textContent).toContain('Thinking');
    // One line of it, and the rest behind "show all".
    const shown = stub.querySelector('pre')?.textContent ?? '';
    expect(shown.split('\n')).toHaveLength(1);
    expect(stub.textContent).toMatch(/\+\d+ lines \(show all\)/);
    expect(container.querySelector('[data-card-type="thought"]')).toBeNull();
  });
});

describe('afp_areq3b a recorded sub-agent is one row', () => {
  afterEach(() => cleanup());

  for (const recording of [CODEX_ALL_EVENTS, CLAUDE_CODE_ALL_EVENTS]) {
    it(`${recording.meta.name}: Agent(<task>), Done (…) and its report, once`, async () => {
      const all = recordedEventsWithFileEdits(recording);
      const spawn = all.findIndex(event => {
        const e = event as { type?: string; tool_name?: string };
        return e.type === 'tool_use' && /^(task|spawn_agent)$/i.test(e.tool_name ?? '');
      });
      expect(spawn).toBeGreaterThanOrEqual(0);
      // Up to the last completion the parent is told (a later spawn may finish first).
      const completion = all.findLastIndex(event =>
        /^(Sub-agent \S+ completed:|\s*<task-notification>)/.test(
          String(
            (event as { thought?: string; content?: string }).thought ??
              (event as { content?: string }).content ??
              '',
          ),
        ),
      );
      expect(completion).toBeGreaterThan(spawn);
      const { container } = feed(recording, all.slice(spawn, completion + 1), 2);
      await waitFor(() =>
        expect(container.querySelector('[data-testid="activity-subagent-row"]')).toBeTruthy(),
      );
      let prompts = 0;
      for (const row of container.querySelectorAll<HTMLElement>(
        '[data-testid="activity-subagent-row"]',
      )) {
        expect(row.textContent).toMatch(/Agent\(.+\)/);
        expect(row.querySelector('[data-testid="activity-subagent-status"]')?.textContent).toMatch(
          /^Done \(/,
        );
        expect(row.querySelector('[data-testid="activity-subagent-report"]')).toBeTruthy();
        // FST-B-44: opened, the prompt it was started with, then its response.
        const open = row.querySelector<HTMLButtonElement>('[data-testid="activity-subagent-open"]');
        if (open) {
          open.click();
          await waitFor(() =>
            expect(
              row.querySelector('[data-testid="activity-subagent-prompt"]')?.textContent?.trim(),
            ).toBeTruthy(),
          );
          expect(row.textContent).toMatch(/Prompt[\s\S]*Response/);
          prompts++;
        }
      }
      // Every recorded sub-agent here was started with a prompt.
      expect(prompts).toBeGreaterThan(0);
      const text = container.textContent ?? '';
      expect(text).not.toMatch(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/);
      expect(text).not.toMatch(/Sub-agent \S+ completed|task-notification|agentId/);
    });
  }
});

describe("a recorded call's output is shown without the agent's wrapper", () => {
  afterEach(() => cleanup());

  const cases: Array<[RecordedFixture, RegExp, RegExp]> = [
    [CODEX_ALL_EVENTS, /^Chunk ID: /, /Chunk ID:|Wall time:|Original token count:/],
    [CLAUDE_CODE_ALL_EVENTS, /^<tool_use_error>/, /<\/?tool_use_error>/],
  ];
  for (const [recording, wrapped, shown] of cases) {
    for (const level of [1, 2, 3] as Verbosity[]) {
      it(`${recording.meta.name} at level ${level}: no ${String(shown)}`, async () => {
        const events = upTo(recording, event =>
          wrapped.test(String((event as { tool_output?: unknown }).tool_output ?? '')),
        );
        const { container } = feed(recording, events, level);
        await waitFor(() => expect(container.querySelector('[data-row-key]')).toBeTruthy());
        await waitFor(() => expect(container.textContent).toMatch(/Error|\$|⎿|Read|lines/));
        expect(container.textContent).not.toMatch(shown);
      });
    }
  }
});
