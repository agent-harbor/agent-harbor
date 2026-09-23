/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fleet-Connect M8: showing the widened numbers without inventing a second
 * visual language.
 *
 * The rule these exist to protect is that a REPORTING fallback must never
 * masquerade as a change in agent activity. `degraded` is a statement about
 * where the numbers came from, not about what the agents are doing, so it is
 * allowed to reach the tooltip and nothing else.
 */

import { expect, test } from '@playwright/test';

import {
  classifyActivity,
  fleetMachineCount,
  fleetMenuSection,
  formatTooltip,
  isFleetScope,
  type TrayActivity,
} from '../tray-activity';

function activity(overrides: Partial<TrayActivity> = {}): TrayActivity {
  return {
    activeAgents: 3,
    tokensPerSec: 120,
    targetTokensPerSec: 200,
    ...overrides,
  };
}

test.describe('Fleet-Connect M8 — fleet-aware tray rendering', () => {
  test('the tooltip names the fleet breadth when scope is fleet', () => {
    const fleet = activity({
      scope: 'fleet',
      executors: [
        { deviceName: 'laptop', activeAgents: 1, tokensPerSec: 40, online: true },
        { deviceName: 'builder', activeAgents: 2, tokensPerSec: 80, online: true },
      ],
    });
    const state = classifyActivity(fleet, Date.now());
    const tip = formatTooltip(fleet, state);

    // "3 active" must not be readable as three agents on this laptop.
    expect(tip).toContain('3 active');
    expect(tip).toContain('across 2 machines');

    // A local snapshot says nothing about breadth, because there is none.
    const local = activity();
    expect(formatTooltip(local, classifyActivity(local, Date.now()))).not.toContain('across');

    // One machine reads as a machine, not "1 machines".
    const single = activity({
      scope: 'fleet',
      executors: [{ deviceName: 'laptop', activeAgents: 3, tokensPerSec: 120, online: true }],
    });
    expect(formatTooltip(single, classifyActivity(single, Date.now()))).toContain(
      'across 1 machine',
    );
  });

  test('a degraded fleet feed does not change the activity state', () => {
    const now = Date.now();
    const base = activity();
    const degraded = activity({ degraded: true });

    // Identical activity inputs must classify identically. The icon is about
    // the agents; where the numbers came from is not the icon's business.
    expect(classifyActivity(degraded, now)).toBe(classifyActivity(base, now));

    // Across every state, not just the busy one.
    for (const [agents, rate] of [
      [0, 0],
      [1, 0],
      [2, 5],
      [4, 400],
    ] as Array<[number, number]>) {
      const plain = activity({ activeAgents: agents, tokensPerSec: rate });
      const flagged = activity({ activeAgents: agents, tokensPerSec: rate, degraded: true });
      expect(
        classifyActivity(flagged, now),
        `degraded must not reclassify ${agents} agents at ${rate} tok/s`,
      ).toBe(classifyActivity(plain, now));
    }

    // But the tooltip does disclose it — silently showing fewer agents would
    // be the worse failure.
    const tip = formatTooltip(degraded, classifyActivity(degraded, now));
    expect(tip).toContain('fleet reporting unavailable');
  });

  test('the tray menu lists fleet executors with offline machines dimmed', () => {
    const rows = fleetMenuSection(
      activity({
        scope: 'fleet',
        executors: [
          { deviceName: 'laptop', activeAgents: 1, tokensPerSec: 40, online: true },
          { deviceName: 'asleep', activeAgents: 2, tokensPerSec: 0, online: false },
        ],
      }),
    );

    // A heading naming the breadth, then one row per machine.
    expect(rows[0].label).toContain('2 machines');
    expect(rows[0].enabled, 'the heading is not selectable').toBe(false);

    const laptop = rows.find(r => r.deviceName === 'laptop');
    expect(laptop?.label).toBe('laptop — 1 agent');
    expect(laptop?.enabled).toBe(true);

    // The offline machine is LISTED and dimmed, not hidden: a machine that
    // went to sleep with an agent on it is what the user opened this menu for.
    const asleep = rows.find(r => r.deviceName === 'asleep');
    expect(asleep, 'an offline machine must still be listed').toBeTruthy();
    expect(asleep?.label).toContain('offline');
    expect(asleep?.label).toContain('2 agents');
    expect(asleep?.enabled, 'and must render dimmed').toBe(false);

    // A local snapshot contributes no fleet section at all.
    expect(fleetMenuSection(activity())).toEqual([]);
    // Nor does a fleet snapshot with nothing to list.
    expect(fleetMenuSection(activity({ scope: 'fleet', executors: [] }))).toEqual([]);
  });

  test('the tray renders an unknown scope as local', () => {
    const now = Date.now();
    const noScope = activity();
    // A frame from a pre-M7 server, and one with a scope this build does not
    // know, must both render exactly as local rather than guessing.
    const unknownScope = activity({ scope: 'galactic' as unknown as 'fleet' });

    for (const snapshot of [noScope, unknownScope]) {
      expect(isFleetScope(snapshot)).toBe(false);
      expect(fleetMachineCount(snapshot)).toBe(0);
      expect(fleetMenuSection(snapshot)).toEqual([]);
      expect(formatTooltip(snapshot, classifyActivity(snapshot, now))).toBe(
        formatTooltip(noScope, classifyActivity(noScope, now)),
      );
    }
  });
});
