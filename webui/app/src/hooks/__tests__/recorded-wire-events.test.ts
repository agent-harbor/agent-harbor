/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The GUI feed renders the server's real wire events (the recorded fixtures'
 * `events.wire.json`, as `GET /api/v1/sessions/{id}/events` publishes them):
 * every event the feed does not deliberately skip yields a card, and a
 * `tool_result` pairs with its `tool_use` into one card.
 */

import { describe, expect, it } from 'vitest';

import type { SessionEvent } from '~/lib/api';
import {
  buildCardsWithLinkSpans,
  convertSessionEventToCard,
  createTimelineFromEvents,
} from '@agent-harbor/webui-shared/hooks/useActivityTimeline';
import { RECORDED_FIXTURES } from '../../stories/fixtures/recorded';

/**
 * Wire types with no card on purpose (see `convertSessionEventToCard`): usage,
 * activity observations, and an interactive session's own state (waiting for
 * input, resumed, its closing report), which the status row shows.
 */
const SKIPPED = new Set([
  'llm_usage',
  'session_activity_observation',
  'session_awaiting_input',
  'session_awaiting_input_kind',
  'session_resumed',
  'agent_session_report',
]);

describe.each(RECORDED_FIXTURES.map(fixture => [fixture.meta.name, fixture] as const))(
  'recorded fixture %s',
  (_name, fixture) => {
    const wire = fixture.wireEvents;

    it('every non-skipped wire event yields a card', () => {
      const missing = wire
        .filter(event => !SKIPPED.has(event.type))
        .filter(event => convertSessionEventToCard(event) === null)
        .map(event => event.type);
      expect(missing).toEqual([]);
      expect(wire.some(event => SKIPPED.has(event.type))).toBe(true);
    });

    it('pairs each tool_result with its tool_use into one finished card', () => {
      const cards = buildCardsWithLinkSpans(wire);
      const uses = wire.filter(event => event.type === 'tool_use') as Array<
        Extract<SessionEvent, { type: 'tool_use' }>
      >;
      const toolCards = cards.filter(card => card.id.startsWith('tool-'));
      expect(toolCards.map(card => card.id)).toEqual(
        uses.map(use => `tool-${use.tool_execution_id}`),
      );
      for (const card of toolCards) {
        if (card.type !== 'ran') continue;
        const content = card.content as { command: string; exitCode?: number };
        // The command comes from the tool_use, the exit code from the result.
        expect(content.command).not.toBe('');
        expect(content.exitCode).toBeTypeOf('number');
      }
      // The timeline holds each card once (several `llm_request`s can share a
      // timestamp, hence an id); every paired tool card is among them.
      const timeline = createTimelineFromEvents(wire);
      expect(timeline.cardCount).toBe(new Set(cards.map(card => card.id)).size);
      for (const card of toolCards) expect(timeline.getCard(card.id)).toEqual(card);
    });
  },
);

describe('wire tool calls', () => {
  const coverage = RECORDED_FIXTURES.find(f => f.meta.name === 'webui_feed_coverage')!;

  it('a shell call shows its command line and a failed call its failure', () => {
    const cards = buildCardsWithLinkSpans(coverage.wireEvents);
    const ran = cards.filter(card => card.type === 'ran');
    const failed = ran.filter(card => (card.content as { exitCode: number }).exitCode !== 0);
    expect(ran.length).toBeGreaterThan(0);
    expect(failed.length).toBeGreaterThan(0);
  });

  it('a Read is a read card and a Write or Edit an edited card, relative to the workspace', () => {
    const cards = buildCardsWithLinkSpans(coverage.wireEvents);
    const read = cards.find(card => card.type === 'read');
    expect((read?.content as { files: Array<{ path: string }> }).files[0]?.path).toBe('src/lib.rs');
    const edited = cards.filter(card => card.type === 'edited');
    // The Write and the Edit come in one response: their order on the wire is
    // the recorder's, not the scenario's.
    expect(
      edited
        .map(card => (card.content as { files: Array<{ path: string }> }).files[0]?.path)
        .sort(),
    ).toEqual(['src/lib.rs', 'src/slug.rs']);
  });

  it('a codex exec takes the exit code the shell printed', () => {
    const codex = RECORDED_FIXTURES.find(f => f.meta.name === 'codex_all_events')!;
    const first = buildCardsWithLinkSpans(codex.wireEvents).find(card => card.type === 'ran');
    expect(first?.content).toMatchObject({ command: 'cat "Cargo.toml"', exitCode: 0 });
  });
});

describe('deleted files', () => {
  it('a file edit that removes the whole file is a deleted card', () => {
    const coverage = RECORDED_FIXTURES.find(f => f.meta.name === 'webui_feed_coverage')!;
    const cards = buildCardsWithLinkSpans(coverage.feedEvents);
    const deleted = cards.filter(card => card.type === 'deleted');
    expect(deleted.map(card => card.content)).toEqual([{ files: [{ path: 'project.toml' }] }]);
    // An edit that keeps the file stays an edit.
    expect(cards.filter(card => card.type === 'edited').length).toBeGreaterThan(0);
  });

  it('every non-skipped feed event yields a card or is a known non-card event', () => {
    for (const fixture of RECORDED_FIXTURES) {
      const missing = fixture.feedEvents
        .filter(event => !['diff', 'status', 'sub_agent'].includes(event.type))
        .filter(event => convertSessionEventToCard(event) === null)
        .map(event => event.type);
      expect(missing).toEqual([]);
    }
  });
});
