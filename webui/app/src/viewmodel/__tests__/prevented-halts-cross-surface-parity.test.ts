/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Cross-surface parity for the prevented-halts metric
 * (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): the TUI and the WebUI show
 * the **same** number for the same recorded session, because both are given
 * the same published payload.
 *
 * This is the WebUI half. The Rust half —
 * `crates/ah-tui/tests/prevented_halts_published.rs`,
 * `test_prevented_halts_tui_and_webui_show_the_same_count_for_one_recorded_session`
 * — runs the real derivation (`ah_analytics::SessionPreventedHalts`) over a
 * recorded session, asserts the published payload and the TUI indicator built
 * from it, and writes both into the shared fixture this test reads. Neither
 * side's number is hand-copied: the Rust side owns the fixture (it is
 * regenerated with `AH_UPDATE_PREVENTED_HALTS_FIXTURE=1`), and this side
 * asserts the chip agrees with it.
 *
 * What catches a drift:
 * - the derivation, the payload shape or the TUI label changes → the Rust half
 *   fails until the fixture is regenerated;
 * - a regenerated fixture the chip disagrees with → this test fails;
 * - the chip stops reading the published count (or starts counting events
 *   again) → this test fails, because the fixture's `recordedEvents` cannot
 *   produce the fixture's count by any count this page could perform.
 *
 * The fixture is the only shared state; no network, no DOM, no mocks.
 */

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, it, expect } from 'vitest';
import {
  deriveTaskHealthChips,
  readPreventedHaltsPublication,
} from '@agent-harbor/webui-shared/viewmodel/task-health-chips-vm';

const here = dirname(fileURLToPath(import.meta.url));
/** `webui/app/src/viewmodel/__tests__` → the repository root. */
const FIXTURE_PATH = resolve(
  here,
  '../../../../../crates/ah-tui/tests/fixtures/prevented_halts_cross_surface.json',
);

interface ParityFixture {
  sessionId: string;
  recordedEvents: Record<string, unknown>[];
  publication: { type: string; count: number; timestamp: number };
  tuiHaltsLabel: string;
}

const fixture = JSON.parse(readFileSync(FIXTURE_PATH, 'utf8')) as ParityFixture;

/** The page's holding rule: the last publication on the stream wins. */
function heldPreventedHalts(events: ReadonlyArray<Record<string, unknown>>): number | undefined {
  let held: number | undefined;
  for (const event of events) {
    const published = readPreventedHaltsPublication(event);
    if (published !== undefined) held = published;
  }
  return held;
}

describe('test_prevented_halts_tui_and_webui_show_the_same_count_for_one_recorded_session', () => {
  it('the chip renders the number the session host published, and the TUI label', () => {
    const published = readPreventedHaltsPublication(fixture.publication);
    expect(published).toBe(fixture.publication.count);

    const chips = deriveTaskHealthChips({
      sessionId: fixture.sessionId,
      preventedHalts: published ?? 0,
      changesRecorded: 0,
      diskBytes: 0,
    });

    expect(chips.haltsPrevented.count).toBe(fixture.publication.count);
    // The one number, rendered the same way on both surfaces.
    expect(chips.haltsPrevented.label).toBe(fixture.tuiHaltsLabel);
  });

  it('reaches that number from the publication alone, not from the recorded events', () => {
    // The recorded events include the five source episodes and their retried
    // records. The chip is told nothing by them: only the publication carries
    // a count.
    expect(fixture.recordedEvents.length).toBeGreaterThan(fixture.publication.count);
    expect(heldPreventedHalts(fixture.recordedEvents)).toBeUndefined();

    // The whole stream — the recorded events followed by the host's
    // publication, as a surface receives them — yields exactly the published
    // number.
    expect(heldPreventedHalts([...fixture.recordedEvents, fixture.publication])).toBe(
      fixture.publication.count,
    );
  });

  it('agrees with the TUI after a later publication, too', () => {
    // The publication is a level: the host republishing a higher count moves
    // both surfaces together, with no second rule anywhere.
    const later = { type: 'prevented_halts', count: fixture.publication.count + 1, timestamp: 99 };
    const held = heldPreventedHalts([fixture.publication, later]);
    expect(held).toBe(fixture.publication.count + 1);
    expect(
      deriveTaskHealthChips({
        sessionId: fixture.sessionId,
        preventedHalts: held ?? 0,
        changesRecorded: 0,
        diskBytes: 0,
      }).haltsPrevented.label,
    ).toBe(`${fixture.publication.count + 1} halts prevented`);
  });
});
