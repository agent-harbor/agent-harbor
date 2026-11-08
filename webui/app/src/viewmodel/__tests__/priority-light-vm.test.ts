/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ5 (specs/WebUI-Task-Details-Page.md): the priority light's levels.
 * Pure logic, no mocks.
 */

import { describe, expect, it } from 'vitest';

import { PRIORITY_LIGHT_LEVELS, priorityLight } from '../priority-light-vm';

describe('priority light view model', () => {
  it('tdp_areq5_priority_light_levels', () => {
    // Three chevrons are always drawn; the lit ones show the level.
    expect(priorityLight('urgent')).toMatchObject({
      level: 'urgent',
      lit: 3,
      total: 3,
      tone: 'urgent',
    });
    expect(priorityLight('high')).toMatchObject({ level: 'high', lit: 2, total: 3, tone: 'high' });
    expect(priorityLight('normal')).toMatchObject({
      level: 'normal',
      lit: 1,
      total: 3,
      tone: 'normal',
    });
    expect(priorityLight('low')).toMatchObject({ level: 'low', lit: 0, total: 3, tone: 'low' });
  });

  it('tdp_areq5_a_session_without_a_level_is_normal', () => {
    expect(priorityLight(undefined)).toEqual(priorityLight('normal'));
  });

  it('tdp_areq5_accessible_names_name_the_level', () => {
    expect(priorityLight('high').label).toBe('Priority: high');
    expect(priorityLight(undefined).label).toBe('Priority: normal');
  });

  it('tdp_areq5_the_menu_lists_every_level_most_urgent_first_with_the_inbox_keys', () => {
    expect(PRIORITY_LIGHT_LEVELS.map(entry => entry.level)).toEqual([
      'urgent',
      'high',
      'normal',
      'low',
    ]);
    // The inbox's keys 1 to 4 set these levels in this order.
    expect(PRIORITY_LIGHT_LEVELS.map(entry => entry.key)).toEqual(['1', '2', '3', '4']);
  });
});
