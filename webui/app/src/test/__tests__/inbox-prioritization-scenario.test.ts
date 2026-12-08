/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Inbox Prioritization M5 scenario: sessions arrive, stop and expire, and the
 * header's Next / Prev order, the chips and the explanation line on the
 * task-details strip follow each step
 * (tests/scenarios/webui-inbox/inbox-prioritization.yaml).
 *
 * The server's responses are the timeline's `inbox` steps, in the shape
 * `GET /api/v1/inbox` serves; the order inside each is the server's, which
 * the WebUI never recomputes. Time is the Clock service's TestClock. What
 * runs is the code the header and the strip render from: the inbox
 * navigator, the chip models and the live explanation line.
 *
 * @tag inbox-prioritization
 * @spec specs/Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { Effect } from 'effect';
import * as yaml from 'js-yaml';
import { beforeEach, describe, expect, it } from 'vitest';

import type { InboxItem, SessionPriority } from '@agent-harbor/rest-client';
import {
  InboxNavigator,
  liveExplanation,
  priorityChip,
  warmthChip,
} from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import {
  TestClockImpl,
  advanceTime,
  resetTestTime,
} from '@agent-harbor/webui-shared/services/clock';

const SCENARIO = path.resolve(
  __dirname,
  '../../../../../tests/scenarios/webui-inbox/inbox-prioritization.yaml',
);

interface ScenarioItem {
  session: string;
  priority: SessionPriority;
  effective: SessionPriority;
  /** Seconds before the server's now that the item entered. */
  entered: number;
  /** Seconds to the cache deadline by the server's clock. */
  left?: number;
  confidence?: 'exact' | 'estimated' | 'learned';
  cold?: boolean;
  explanation: string;
}

interface Expectation {
  count?: number;
  current?: string | null;
  position?: string;
  canPrev?: boolean;
  next?: string;
  warmth?: string;
  explanation?: string;
  priorityChip?: string | null;
}

interface Step {
  at: number;
  inbox?: ScenarioItem[];
  action?: 'next' | 'prev' | 'show';
  /** The session `show` opens (from its card, a link). */
  session?: string;
  expect?: Expectation;
}

interface Scenario {
  serverAheadSecs: number;
  timeline: Step[];
}

const T0 = Date.parse('2026-11-04T21:00:00Z');
const now = () => Effect.runSync(TestClockImpl.now);

function wire(item: ScenarioItem, position: number, serverNowMs: number): InboxItem {
  const cacheWarmth = item.cold
    ? { state: 'cold' as const, confidence: 'exact' as const }
    : item.left !== undefined
      ? {
          state: 'warm' as const,
          confidence: item.confidence ?? 'exact',
          deadline: new Date(serverNowMs + item.left * 1000).toISOString(),
        }
      : undefined;
  return {
    id: `${item.session}@${serverNowMs - item.entered * 1000}`,
    kind: 'ended_turn',
    session: { id: item.session, agent: 'Claude', status: 'running' },
    priority: item.priority,
    effectivePriority: item.effective,
    position,
    explanation: item.explanation,
    enteredAt: new Date(serverNowMs - item.entered * 1000).toISOString(),
    ...(cacheWarmth ? { cacheWarmth } : {}),
  };
}

beforeEach(() => {
  Effect.runSync(resetTestTime(T0));
});

describe('inbox prioritization scenario', () => {
  it('follows the timeline: order, Prev / Next, chips and explanations', () => {
    const scenario = yaml.load(fs.readFileSync(SCENARIO, 'utf8')) as Scenario;
    expect(scenario.timeline.length).toBeGreaterThan(5);
    const navigator = new InboxNavigator(now);
    const aheadMs = scenario.serverAheadSecs * 1000;
    let checked = 0;

    for (const step of scenario.timeline) {
      Effect.runSync(advanceTime(T0 + step.at * 1000 - now()));
      const where = `at ${step.at}s`;
      if (step.inbox) {
        const serverNow = now() + aheadMs;
        navigator.update({
          items: step.inbox.map((item, index) => wire(item, index + 1, serverNow)),
          generatedAt: new Date(serverNow).toISOString(),
        });
      }
      if (step.action === 'next') navigator.next();
      if (step.action === 'prev') navigator.prev();
      if (step.action === 'show' && step.session) navigator.show(step.session);

      const expected = step.expect;
      if (!expected) continue;
      const current = navigator.current();
      const serverNow = navigator.serverNow();
      if (expected.count !== undefined) expect(navigator.count(), where).toBe(expected.count);
      if (expected.current !== undefined) {
        expect(current?.session?.id ?? null, where).toBe(expected.current);
      }
      if (expected.position !== undefined) {
        const place = navigator.position();
        expect(place ? `${place.index} of ${place.total}` : null, where).toBe(expected.position);
      }
      if (expected.canPrev !== undefined) expect(navigator.canPrev(), where).toBe(expected.canPrev);
      if (expected.next !== undefined) {
        expect(navigator.peekNext()?.session?.id, where).toBe(expected.next);
      }
      if (expected.warmth !== undefined) {
        expect(warmthChip(current?.cacheWarmth, serverNow)?.label, where).toBe(expected.warmth);
      }
      if (expected.explanation !== undefined) {
        expect(current && liveExplanation(current, serverNow), where).toBe(expected.explanation);
      }
      if (expected.priorityChip !== undefined) {
        expect(priorityChip(current?.priority)?.label ?? null, where).toBe(expected.priorityChip);
      }
      checked += 1;
    }
    // Every step with an expectation was checked (the loop did not skip).
    expect(checked).toBe(scenario.timeline.filter(step => step.expect).length);
  });
});
