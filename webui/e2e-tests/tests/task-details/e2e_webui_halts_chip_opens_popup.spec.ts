/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `webui_halts_chip_opens_popup` (milestones/Session-Analytics.milestones.org,
 * M7 Verification; specs/Session-Viewer-Status-Bar.md SVSB-AREQ19, § Halts
 * popup): clicking the instructions card's "N halts prevented" chip opens the
 * halts popup anchored to the chip, with the TUI popup's rows for the same
 * published level, and `Esc` closes it.
 *
 * The page is the Storybook story `Pages/TaskDetails` → `HaltsChip`
 * (`webui/app/src/stories/pages/TaskDetails.stories.tsx`): the production
 * task details page over the default stand-in session whose stream ends with
 * the cross-surface fixture's publication (`haltsPopupTaskDetailsFixture`,
 * `webui/app/src/stand-ins/task-details.ts`). It is `HaltsPopup` without the
 * play step: the chip starts closed, so this test performs the click that
 * opens the popup, and a regression that keeps the popup shut fails here on
 * the popup and not on Storybook's error display (a play step that throws
 * replaces the story with it).
 *
 * The expected rows are read from the fixture the Rust test writes
 * (`crates/ah-tui/tests/fixtures/halts_popup_cross_surface.json`, `tuiPopup`:
 * the TUI popup for `publication`), not restated here.
 *
 * Nothing is mocked: the page and the story render in the real browser; the
 * story is served by Storybook (`STORYBOOK_URL`, default
 * http://localhost:6006). It does not use the session-analytics flows.
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { expect, test } from '@playwright/test';

const STORYBOOK_URL = process.env['STORYBOOK_URL'] ?? 'http://localhost:6006';
const STORY_ID = 'pages-taskdetails--halts-chip';

const FIXTURE_PATH = resolve(
  __dirname,
  '../../../../crates/ah-tui/tests/fixtures/halts_popup_cross_surface.json',
);

/** A popup row as the fixture writes it (`HaltsPopupRow`). */
interface FixtureRow {
  kind: 'heading' | 'note' | 'leaf' | 'nothing' | 'openAnalytics';
  text: string;
  headed?: boolean;
}

/** A row as compared: its kind, its text, and for a leaf whether it is headed. */
interface ComparedRow {
  kind: string;
  text: string;
  headed?: boolean;
}

const compared = (row: FixtureRow): ComparedRow =>
  row.kind === 'leaf'
    ? { kind: row.kind, text: row.text, headed: row.headed === true }
    : { kind: row.kind, text: row.text };

/**
 * The anchoring rule of the shared `anchoredPopupPosition`
 * (`webui/shared/src/lib/popup-position.ts`; modals-and-popups.md POP-11,
 * POP-12, POP-54): the popup opens `POPUP_GAP_PX` (4) below the chip, or
 * above it when the chip's top is in the lower half of the viewport (the
 * instruction card's bottom row). The edge facing the chip may then settle
 * onto a border line less than `POPUP_EDGE_CLEARANCE_PX` (8) away (POP-54:
 * here the bottom row's top rule, on the chip's top edge), but never past the
 * chip's own edge, so the gap is 0 to 4 + 8 px and the popup never covers the
 * chip. Its start edge is the chip's, clamped into the viewport and the card
 * and settled the same way, so the popup always spans part of the chip's
 * columns.
 */
const POPUP_GAP_PX = 4;
const POPUP_EDGE_CLEARANCE_PX = 8;

test.describe('SVSB-AREQ19 halts popup', () => {
  test('webui_halts_chip_opens_popup', async ({ page }) => {
    const fixture = JSON.parse(readFileSync(FIXTURE_PATH, 'utf8')) as {
      tuiPopup: { title: string; rows: FixtureRow[] };
    };
    const expectedRows = fixture.tuiPopup.rows.map(compared);
    expect(expectedRows.length, 'the fixture must hold the TUI popup rows').toBeGreaterThan(1);

    // The chip shows only on an instructions card at least 740 px wide
    // (`usage-halts`, `@min-[740px]`): wide enough with both sidebars open.
    await page.setViewportSize({ width: 1920, height: 1080 });
    await page.goto(`${STORYBOOK_URL}/iframe.html?id=${STORY_ID}&viewMode=story`);

    const chip = page.getByTestId('task-health-chip-halts-prevented');
    const popup = page.getByTestId('halts-popup');
    await expect(chip).toBeVisible({ timeout: 30_000 });
    // The story has no play step: nothing has opened the popup yet.
    await expect(popup).toHaveCount(0);

    await chip.click();
    await expect(popup).toBeVisible();
    await expect(chip).toHaveAttribute('aria-expanded', 'true');
    await expect(popup.getByRole('heading')).toHaveText(fixture.tuiPopup.title);

    // The rows, in order: the TUI popup's for the same published level.
    const rows = popup.locator('[data-halts-popup-row]');
    await expect(rows).toHaveCount(expectedRows.length);
    const shown: ComparedRow[] = await rows.evaluateAll(elements =>
      elements.map(element => {
        const kind = element.getAttribute('data-halts-popup-row') ?? '';
        const text = (element.textContent ?? '').trim();
        return kind === 'leaf'
          ? { kind, text, headed: element.getAttribute('data-headed') === 'true' }
          : { kind, text };
      }),
    );
    expect(shown).toEqual(expectedRows);

    // Anchored to the chip. Let the popup settle (it follows the chip each
    // frame and re-places once its height is measured) before measuring.
    await expect
      .poll(async () => {
        const before = JSON.stringify(await popup.boundingBox());
        await page.waitForTimeout(100);
        return JSON.stringify(await popup.boundingBox()) === before;
      })
      .toBe(true);
    const chipBox = await chip.boundingBox();
    const popupBox = await popup.boundingBox();
    expect(chipBox).not.toBeNull();
    expect(popupBox).not.toBeNull();
    const c = chipBox!;
    const p = popupBox!;
    const horizontalOverlap = Math.min(c.x + c.width, p.x + p.width) - Math.max(c.x, p.x);
    expect(horizontalOverlap, 'the popup spans part of the chip').toBeGreaterThan(0);
    const viewportHeight = page.viewportSize()!.height;
    const above = c.y > viewportHeight / 2;
    // At 1920×1080 the chip sits in the instruction card's bottom row, in the
    // lower half of the viewport, so this story's popup opens above it. Assert
    // the case rather than only deriving it, so a layout change that moves
    // the chip (and with it the placement) fails here instead of silently
    // checking the other branch.
    expect(
      above,
      `the chip is in the lower half, so the popup opens above it (chip ${JSON.stringify(c)}, viewport height ${viewportHeight})`,
    ).toBe(true);
    expect(p.y + p.height, 'the popup is above the chip').toBeLessThanOrEqual(c.y + 0.5);
    const gap = above ? c.y - (p.y + p.height) : p.y - (c.y + c.height);
    const where = `chip ${JSON.stringify(c)}, popup ${JSON.stringify(p)}`;
    expect(gap, `the popup does not cover the chip (${where})`).toBeGreaterThanOrEqual(-0.5);
    expect(
      gap,
      `the popup sits directly ${above ? 'above' : 'below'} the chip (${where})`,
    ).toBeLessThanOrEqual(POPUP_GAP_PX + POPUP_EDGE_CLEARANCE_PX + 0.5);

    // Esc closes it and returns the focus to the chip.
    await page.keyboard.press('Escape');
    await expect(popup).toHaveCount(0);
    await expect(chip).toHaveAttribute('aria-expanded', 'false');
    await expect(chip).toBeFocused();
  });
});
