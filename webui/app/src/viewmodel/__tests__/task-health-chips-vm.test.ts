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
  deriveTaskHealthChips,
  haltsPreventedNavIntent,
  changesRecordedNavIntent,
  formatHaltsPreventedLabel,
  formatChangesRecordedLabel,
  readPreventedHaltsLeaves,
  readPreventedHaltsPublication,
} from '@agent-harbor/webui-shared/viewmodel/task-health-chips-vm';

const MB = 1024 * 1024;

describe('test_webui_task_details_health_chips_store', () => {
  // The replacement for the deleted client-side `countPreventedHaltEvents`
  // (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): the chip now displays the
  // count the session's host published, and updates as further publications
  // arrive, instead of counting the events the page happened to load.
  describe('the published prevented-halts count', () => {
    /** The page's holding rule: the last publication seen wins. */
    function holdPublications(events: ReadonlyArray<Record<string, unknown>>): number | undefined {
      let held: number | undefined;
      for (const event of events) {
        const published = readPreventedHaltsPublication(event);
        if (published !== undefined) held = published;
      }
      return held;
    }

    it('reads the count out of a publication and nothing else', () => {
      expect(readPreventedHaltsPublication({ type: 'prevented_halts', count: 3 })).toBe(3);
      expect(readPreventedHaltsPublication({ type: 'prevented_halts', count: 0 })).toBe(0);
      // Source events are NOT publications: the WebUI never derives from them.
      expect(
        readPreventedHaltsPublication({
          type: 'anti_halting_resume_confirmed',
          interventionId: 'i1',
        }),
      ).toBeUndefined();
      expect(readPreventedHaltsPublication({ type: 'session_resumed', deliverer: 'manager' })).toBe(
        undefined,
      );
      expect(readPreventedHaltsPublication({ type: 'thought' })).toBeUndefined();
      expect(readPreventedHaltsPublication(null)).toBeUndefined();
      expect(readPreventedHaltsPublication(undefined)).toBeUndefined();
    });

    it('ignores a malformed publication so the last known count stands', () => {
      expect(readPreventedHaltsPublication({ type: 'prevented_halts' })).toBeUndefined();
      expect(
        readPreventedHaltsPublication({ type: 'prevented_halts', count: 'two' }),
      ).toBeUndefined();
      expect(readPreventedHaltsPublication({ type: 'prevented_halts', count: -1 })).toBeUndefined();
      expect(
        readPreventedHaltsPublication({ type: 'prevented_halts', count: Number.NaN }),
      ).toBeUndefined();

      expect(
        holdPublications([
          { type: 'prevented_halts', count: 2 },
          { type: 'prevented_halts', count: 'oops' },
        ]),
      ).toBe(2);
    });

    it('shows no count until the host publishes one, then shows what it published', () => {
      // Source events alone tell the chip nothing: the page does not count.
      const sourceEventsOnly = [
        { type: 'anti_halting_resume_confirmed', interventionId: 'i1', timestamp: 10 },
        { type: 'session_resumed', deliverer: 'manager', timestamp: 20 },
      ];
      expect(holdPublications(sourceEventsOnly)).toBeUndefined();
      expect(
        deriveTaskHealthChips({
          sessionId: 's',
          preventedHalts: holdPublications(sourceEventsOnly) ?? 0,
          changesRecorded: 0,
          diskBytes: 0,
        }).haltsPrevented.label,
      ).toBe('0 halts prevented');

      // The host's publication is what the chip shows — including a count the
      // page could not have reached from the two events above.
      expect(holdPublications([...sourceEventsOnly, { type: 'prevented_halts', count: 7 }])).toBe(
        7,
      );
    });

    it('updates live as the host republishes, after the first load', () => {
      const label = (events: ReadonlyArray<Record<string, unknown>>) =>
        deriveTaskHealthChips({
          sessionId: 'sess-live',
          preventedHalts: holdPublications(events) ?? 0,
          changesRecorded: 0,
          diskBytes: 0,
        }).haltsPrevented.label;

      // The stream as it arrives: the initial publication over the session's
      // stored history, then a live episode, then another.
      const stream: Record<string, unknown>[] = [{ type: 'prevented_halts', count: 0 }];
      expect(label(stream)).toBe('0 halts prevented');

      stream.push({ type: 'anti_halting_resume_confirmed', interventionId: 'i1', timestamp: 10 });
      stream.push({ type: 'prevented_halts', count: 1, timestamp: 10 });
      expect(label(stream)).toBe('1 halts prevented');

      // A retried record of the same episode publishes nothing: the dedup
      // lives in the host, so the chip simply does not move.
      stream.push({ type: 'anti_halting_resume_confirmed', interventionId: 'i1', timestamp: 11 });
      expect(label(stream)).toBe('1 halts prevented');

      stream.push({ type: 'session_resumed', deliverer: 'manager', timestamp: 20 });
      stream.push({ type: 'prevented_halts', count: 2, timestamp: 20 });
      expect(label(stream)).toBe('2 halts prevented');
    });
  });

  // The halts popup's rows come from the leaves a publication carries
  // (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ19): only well-formed
  // entries with a positive count may become rows.
  describe('the published prevented-halt leaves', () => {
    it('reads nothing from an event that is not a publication', () => {
      expect(readPreventedHaltsLeaves({ type: 'thought', leaves: [] })).toBeUndefined();
      expect(readPreventedHaltsLeaves({ type: 'prevented_halts' })).toBeUndefined();
      expect(readPreventedHaltsLeaves(null)).toBeUndefined();
    });

    it('reads no leaves from a publication written before the leaves', () => {
      expect(readPreventedHaltsLeaves({ type: 'prevented_halts', count: 2 })).toEqual([]);
      expect(
        readPreventedHaltsLeaves({ type: 'prevented_halts', count: 2, leaves: 'stall.network' }),
      ).toEqual([]);
    });

    it('drops malformed entries and keeps the rest in order', () => {
      expect(
        readPreventedHaltsLeaves({
          type: 'prevented_halts',
          count: 3,
          leaves: [
            null,
            'stall.network',
            { leaf: 'stall.deadlock', count: 2 },
            { leaf: 7, count: 1 },
            { leaf: 'proxy.rate_limit', count: '1' },
            { leaf: 'proxy.overload' },
            { count: 1 },
            { leaf: 'manager.answer', count: Number.NaN },
            { leaf: 'manager.continue', count: Number.POSITIVE_INFINITY },
            { leaf: 'safety.prompt', count: 1 },
          ],
        }),
      ).toEqual([
        { leaf: 'stall.deadlock', count: 2 },
        { leaf: 'safety.prompt', count: 1 },
      ]);
    });

    it('drops zero and negative counts', () => {
      expect(
        readPreventedHaltsLeaves({
          type: 'prevented_halts',
          count: 1,
          leaves: [
            { leaf: 'stall.network', count: 0 },
            { leaf: 'stall.deadlock', count: -1 },
            { leaf: 'proxy.rotation_limit', count: 1 },
          ],
        }),
      ).toEqual([{ leaf: 'proxy.rotation_limit', count: 1 }]);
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
