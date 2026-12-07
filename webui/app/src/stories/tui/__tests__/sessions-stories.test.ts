/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ16: TUI/Sessions has one story per recordable scenario file, and
 * none for a scenario that is not recordable.
 */

import { scenarios } from 'ah-recording:index';
import { describe, expect, it } from 'vitest';

import * as stories from '../Sessions.stories';

describe('TUI/Sessions (WTA-AREQ16)', () => {
  it('has exactly one story per recordable scenario', () => {
    const covered = Object.entries(stories)
      .filter(([name]) => name !== 'default')
      .map(([, story]) => (story as { args: { scenario: string } }).args.scenario);
    expect([...covered].sort()).toEqual(scenarios.map(scenario => scenario.name).sort());
  });
});
