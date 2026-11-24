/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M4 — Task Details health chips ViewModel tests.
 *
 * Lowest-layer Vitest unit tests: the store/viewmodel derives the
 * halts-prevented and changes-recorded+disk chips and their deep-link targets
 * from session data. Pure functions — no DOM/SolidJS.
 */

import { describe, it, expect } from 'vitest';
import {
  countPreventedHaltEvents,
  deriveTaskHealthChips,
  haltsPreventedNavIntent,
  changesRecordedNavIntent,
  formatHaltsPreventedLabel,
  formatChangesRecordedLabel,
  type PreventedHaltSourceEvent,
} from '@agent-harbor/webui-shared/viewmodel/task-health-chips-vm';

const MB = 1024 * 1024;

describe('test_webui_task_details_health_chips_store', () => {
  describe('countPreventedHaltEvents', () => {
    it('counts each distinct prevented-halt source event kind', () => {
      const events: PreventedHaltSourceEvent[] = [
        { type: 'proxy_credential_rotated', upstreamRequestId: 'r1', accountRotatedTo: 'acct-b' },
        { type: 'proxy_rate_limit_absorbed', upstreamRequestId: 'r2' },
        { type: 'dispatcher_restarted', campaignId: 'c1', restartSeq: 1 },
        { type: 'anti_halting_resume_confirmed', interventionId: 'i1' },
        { type: 'session_resumed', deliverer: 'manager', timestamp: 100 },
      ];
      expect(countPreventedHaltEvents(events)).toBe(5);
    });

    it('dedups redundant re-records of the same episode', () => {
      const events: PreventedHaltSourceEvent[] = [
        // Same upstream request retried several times -> one rate-limit episode.
        { type: 'proxy_rate_limit_absorbed', upstreamRequestId: 'r2', attempts: 1 },
        { type: 'proxy_rate_limit_absorbed', upstreamRequestId: 'r2', attempts: 2 },
        // Same dispatcher restart re-emitted -> one restart episode.
        { type: 'dispatcher_restarted', campaignId: 'c1', restartSeq: 1 },
        { type: 'dispatcher_restarted', campaignId: 'c1', restartSeq: 1 },
        // Distinct restart of the same campaign -> a second episode.
        { type: 'dispatcher_restarted', campaignId: 'c1', restartSeq: 2 },
      ];
      expect(countPreventedHaltEvents(events)).toBe(3);
    });

    it('counts only Manager-delivered resumes, not human/system', () => {
      const events: PreventedHaltSourceEvent[] = [
        { type: 'session_resumed', deliverer: 'manager', timestamp: 10 },
        { type: 'session_resumed', deliverer: 'human', timestamp: 20 },
        { type: 'session_resumed', deliverer: 'system', timestamp: 30 },
        // Manager continuation at a distinct instant -> a second episode.
        { type: 'session_resumed', deliverer: 'manager', timestamp: 40 },
      ];
      expect(countPreventedHaltEvents(events)).toBe(2);
    });

    it('ignores non-source events and handles empty/undefined input', () => {
      expect(countPreventedHaltEvents([{ type: 'thought' }, { type: 'tool_use' }])).toBe(0);
      expect(countPreventedHaltEvents([])).toBe(0);
      expect(countPreventedHaltEvents(null)).toBe(0);
      expect(countPreventedHaltEvents(undefined)).toBe(0);
    });
  });

  describe('deriveTaskHealthChips', () => {
    it('derives both chips with counts, labels and disk footprint', () => {
      const chips = deriveTaskHealthChips({
        sessionId: 'sess-1',
        preventedHalts: 3,
        changesRecorded: 5,
        diskBytes: 412 * MB,
      });

      expect(chips.haltsPrevented.icon).toBe('halts-prevented');
      expect(chips.haltsPrevented.count).toBe(3);
      expect(chips.haltsPrevented.label).toBe('3 halts prevented');
      expect(chips.haltsPrevented.testId).toBe('task-health-chip-halts-prevented');

      expect(chips.changesRecorded.icon).toBe('changes-recorded');
      expect(chips.changesRecorded.count).toBe(5);
      expect(chips.changesRecorded.diskBytes).toBe(412 * MB);
      expect(chips.changesRecorded.diskLabel).toBe('412 MB');
      expect(chips.changesRecorded.label).toBe('5 changes recorded · 412 MB');
      expect(chips.changesRecorded.testId).toBe('task-health-chip-changes-recorded');
    });

    it('derives deep-link targets: halts -> analytics session view, changes -> snapshot browser', () => {
      const chips = deriveTaskHealthChips({
        sessionId: 'sess-42',
        preventedHalts: 1,
        changesRecorded: 2,
        diskBytes: 1024,
      });

      expect(chips.haltsPrevented.nav).toEqual({
        target: 'analytics-session',
        sessionId: 'sess-42',
        route: '/analytics/sessions/sess-42',
      });
      expect(chips.changesRecorded.nav).toEqual({
        target: 'snapshot-browser',
        sessionId: 'sess-42',
        route: '/tasks/sess-42?panel=snapshot-browser',
      });

      // Intent builders agree with the derived chips.
      expect(haltsPreventedNavIntent('sess-42')).toEqual(chips.haltsPrevented.nav);
      expect(changesRecordedNavIntent('sess-42')).toEqual(chips.changesRecorded.nav);
    });

    it("shows the changes recorded by the TUI's rule: whenever snapshots are taken, at any count", () => {
      for (const changesRecorded of [0, 7]) {
        const base = { sessionId: 's', preventedHalts: 0, changesRecorded, diskBytes: 0 };
        expect(deriveTaskHealthChips(base).changesRecorded.shown).toBe(true);
        expect(deriveTaskHealthChips({ ...base, recordsChanges: true }).changesRecorded.shown).toBe(
          true,
        );
        expect(
          deriveTaskHealthChips({ ...base, recordsChanges: false }).changesRecorded.shown,
        ).toBe(false);
      }
    });

    it('clamps negative/fractional inputs and formats zero disk', () => {
      const chips = deriveTaskHealthChips({
        sessionId: 's',
        preventedHalts: -2,
        changesRecorded: 3.9,
        diskBytes: -10,
      });
      expect(chips.haltsPrevented.count).toBe(0);
      expect(chips.changesRecorded.count).toBe(3);
      expect(chips.changesRecorded.diskBytes).toBe(0);
      expect(chips.changesRecorded.label).toBe('3 changes recorded · 0 B');
    });

    it('labels zero recorded changes as snapshots to avoid confusing them with file diffs', () => {
      const chips = deriveTaskHealthChips({
        sessionId: 's',
        preventedHalts: 0,
        changesRecorded: 0,
        diskBytes: 0,
      });

      expect(chips.changesRecorded.count).toBe(0);
      expect(chips.changesRecorded.label).toBe('0 snapshots recorded · 0 B');
    });

    it('uses singular grammar for one recorded change', () => {
      expect(formatChangesRecordedLabel(1, MB)).toBe('1 change recorded · 1.0 MB');
    });

    it('label formatters match the derived labels', () => {
      expect(formatHaltsPreventedLabel(7)).toBe('7 halts prevented');
      expect(formatChangesRecordedLabel(4, 2 * MB)).toBe('4 changes recorded · 2.0 MB');
    });
  });
});
