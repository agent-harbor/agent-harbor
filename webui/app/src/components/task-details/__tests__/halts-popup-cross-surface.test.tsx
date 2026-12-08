/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * webui_halts_chip_opens_popup (milestones/Session-Analytics.milestones.org,
 * M7 Verification; `specs/Session-Viewer-Status-Bar.md` SVSB-AREQ19, § Halts
 * popup; `specs/Design-System/WebUI/instruction-card.md` CARD-15): the halts
 * chip opens the halts popup, anchored to it, with the same rows as the TUI's
 * halts popup for the same session.
 *
 * "The same rows as the TUI" is checked against rows the TUI produced: the
 * cross-surface fixture `crates/ah-tui/tests/fixtures/halts_popup_cross_surface.json`
 * is written by the Rust test
 * `test_halts_popup_tui_rows_for_the_webui_on_the_parity_session` from the TUI
 * popup's own lines (`halts_popup_lines`) over the leaves the TUI's view model
 * held after the host's publication, together with that publication and the
 * leaf table the server serves (`GET /api/v1/analytics/prevented-halt-leaves`,
 * the handler's own builder). The Rust test fails while the file is stale, so
 * the rows compared here are the TUI's current rows. Nothing below writes a
 * leaf name, a group name or the note.
 *
 * - **The story.** The task page's `HaltsPopup` story is rendered as Storybook
 *   renders it: the production page and ViewModel over the stand-in services,
 *   whose stream ends with the fixture's publication and whose
 *   `getPreventedHaltLeaves` answers the fixture's table. A click on the chip
 *   opens the popup; its title and rows equal the TUI's; it is anchored to
 *   the chip (the chip controls it, and it sits where the shared
 *   `anchoredPopupPosition` places a popup for that chip); `Esc` closes it and
 *   returns the focus. The same page, its router service's navigations
 *   recorded, navigates to the session's analytics on `Open analytics`.
 * - **More levels.** The chip component, given each further published level
 *   of the fixture (the stalled commands headed with their note, no
 *   prevented halt, a key the table does not hold, every leaf), shows the
 *   TUI's rows for it.
 *
 * Stand-ins: the page's services (the WebUI's stand-in REST client, which
 * answers from the fixture; justified by WTA-AREQ10: a story mocks only the
 * services its ViewModel uses) and jsdom's layout, which has no geometry, so
 * the chip's rectangle is given.
 */

import { appendFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import type { JSX } from 'solid-js';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

import { TaskHealthChips } from '@agent-harbor/webui-shared/components/task-details/TaskHealthChips';
import { anchoredPopupPosition } from '@agent-harbor/webui-shared/lib/popup-position';
import type { HaltsPopupRow } from '@agent-harbor/webui-shared/viewmodel/halts-popup-vm';
import { deriveTaskHealthChips } from '@agent-harbor/webui-shared/viewmodel/task-health-chips-vm';

import { HALTS_POPUP_FIXTURE as fixture } from '../../../stand-ins/halts-popup';
import { haltsPopupTaskDetailsFixture } from '../../../stand-ins/task-details';
import { page } from '../../../stories/pages/task-details-page';
import * as stories from '../../../stories/pages/TaskDetails.stories';

vi.setConfig({ testTimeout: 90_000 });

// ---- per-test log file ------------------------------------------------------

let logPath = '';

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-webui-halts-popup-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  context.onTestFailed(() => {
    console.error(`test log: ${logPath}`);
  });
});

afterEach(cleanup);

// xterm asks for the device pixel ratio's media query, which jsdom lacks.
beforeAll(() => {
  if (!window.matchMedia) {
    window.matchMedia = ((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
  }
});

// ---- helpers ----------------------------------------------------------------

/** The popup's rows as the fixture records the TUI's: kind, text, and `headed` for a leaf. */
function renderedRows(popup: HTMLElement): HaltsPopupRow[] {
  return [...popup.querySelectorAll<HTMLElement>('[data-halts-popup-row]')].map(element => {
    const kind = element.dataset['haltsPopupRow'] as HaltsPopupRow['kind'];
    const text = element.textContent ?? '';
    return kind === 'leaf'
      ? { kind, text, headed: element.dataset['headed'] === 'true' }
      : { kind, text };
  });
}

/** A rectangle for the chip, in the bottom half of the viewport (the card's bottom row). */
function placeChip(chip: HTMLElement): DOMRect {
  const rect = {
    x: 600,
    y: window.innerHeight - 60,
    left: 600,
    top: window.innerHeight - 60,
    right: 720,
    bottom: window.innerHeight - 36,
    width: 120,
    height: 24,
    toJSON: () => ({}),
  } as DOMRect;
  chip.getBoundingClientRect = () => rect;
  return rect;
}

interface StoryLike {
  args?: Record<string, unknown>;
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
}

// ---- the story --------------------------------------------------------------

describe('webui_halts_chip_opens_popup', () => {
  it('the fixture is the TUI popup for a non-trivial session', () => {
    // Vacuity guards: the parity session publishes five leaves; its TUI popup
    // has a heading, a note, leaf rows and Open analytics.
    expect(fixture.publication.leaves).toHaveLength(5);
    const kinds = new Set(fixture.tuiPopup.rows.map(row => row.kind));
    expect([...kinds].sort()).toEqual(['heading', 'leaf', 'note', 'openAnalytics']);
    expect(fixture.leafTable.leaves.length).toBeGreaterThanOrEqual(16);
    expect(fixture.cases.length).toBeGreaterThanOrEqual(4);
  });

  it('the HaltsPopup story: the chip opens the TUI rows, anchored to the chip; Esc closes it', async () => {
    const story = (stories as unknown as Record<string, StoryLike>)['HaltsPopup'];
    expect(story?.render, 'the task page has a HaltsPopup story').toBeTypeOf('function');
    const history = createMemoryHistory();
    history.set({ value: '/tasks/story' });
    render(() => (
      <MemoryRouter history={history}>
        <Route path="/tasks/:id" component={() => story!.render!(story!.args ?? {}, {})} />
        <Route
          path="/analytics/sessions/:id"
          component={() => <div data-testid="analytics-destination" />}
        />
      </MemoryRouter>
    ));

    const chip = await screen.findByTestId(
      'task-health-chip-halts-prevented',
      {},
      { timeout: 30_000 },
    );
    // The chip shows the publication's count, once the stream's last level is in.
    await waitFor(
      () => expect(chip.textContent).toBe(`${fixture.publication.count} halts prevented`),
      { timeout: 30_000 },
    );
    // CARD-15: a button whose tooltip names what it opens.
    expect(chip.tagName).toBe('BUTTON');
    expect(chip.getAttribute('title')).toMatch(/halts popup/);
    expect(chip.getAttribute('aria-haspopup')).toBe('dialog');
    expect(chip.getAttribute('aria-expanded')).toBe('false');

    const rect = placeChip(chip);
    fireEvent.click(chip);
    const popup = await screen.findByTestId('halts-popup');

    // The TUI's title and rows, once the leaf table has arrived (the rows
    // carry names only from it).
    await waitFor(() => expect(renderedRows(popup)).toEqual(fixture.tuiPopup.rows));
    log(`rows: ${JSON.stringify(renderedRows(popup), null, 2)}`);
    const title = document.getElementById(popup.getAttribute('aria-labelledby') ?? '');
    expect(title?.textContent).toBe(fixture.tuiPopup.title);
    expect(popup.getAttribute('role')).toBe('dialog');

    // Anchored to the chip: the chip controls it, it is portalled out of the
    // card, and it sits where the shared placement puts a popup for this
    // chip — above it, the chip being in the bottom half.
    expect(chip.getAttribute('aria-expanded')).toBe('true');
    expect(chip.getAttribute('aria-controls')).toBe(popup.id);
    expect(popup.closest('[data-testid="task-health-chips"]')).toBeNull();
    expect(popup.classList.contains('popup-surface')).toBe(true);
    const expected = anchoredPopupPosition(chip, 352);
    log(
      `chip ${JSON.stringify(rect)} -> expected ${JSON.stringify(expected)}; style ${popup.getAttribute('style')}`,
    );
    expect(expected.bottom).toBeDefined();
    expect(popup.style.bottom).toBe(`${expected.bottom}px`);
    expect(popup.style.left).toBe(`${expected.left}px`);
    expect(popup.style.width).toBe(`${expected.width}px`);

    // Esc closes it and gives the chip the focus back.
    fireEvent.keyDown(document, { key: 'Escape' });
    await waitFor(() => expect(screen.queryByTestId('halts-popup')).toBeNull());
    expect(document.activeElement).toBe(chip);
  });

  it('Open analytics, the popup’s last row, has the page open the session’s analytics', async () => {
    // The page as the HaltsPopup story builds it, with the router service's
    // navigations recorded (the stand-in router records and does not move).
    const navigated: string[] = [];
    const history = createMemoryHistory();
    history.set({ value: '/tasks/story' });
    render(() => (
      <MemoryRouter history={history}>
        <Route
          path="/tasks/:id"
          component={() =>
            page(
              haltsPopupTaskDetailsFixture(),
              {},
              {
                services: services => ({
                  ...services,
                  router: { ...services.router, navigate: (path: string) => navigated.push(path) },
                }),
              },
            )
          }
        />
      </MemoryRouter>
    ));
    const chip = await screen.findByTestId(
      'task-health-chip-halts-prevented',
      {},
      { timeout: 30_000 },
    );
    await waitFor(
      () => expect(chip.textContent).toBe(`${fixture.publication.count} halts prevented`),
      { timeout: 30_000 },
    );
    fireEvent.click(chip);
    const popup = await screen.findByTestId('halts-popup');
    const open = popup.querySelector<HTMLButtonElement>('[data-halts-popup-row="openAnalytics"]');
    expect(open?.tagName).toBe('BUTTON');
    fireEvent.click(open!);
    expect(navigated).toEqual([chip.dataset['navRoute']]);
    expect(navigated[0]).toMatch(/^\/analytics\/sessions\/[^/]+$/);
    expect(screen.queryByTestId('halts-popup')).toBeNull();
  });

  // ---- further published levels ---------------------------------------------

  for (const level of fixture.cases) {
    it(`the chip opens the TUI rows for: ${level.name}`, async () => {
      const chips = deriveTaskHealthChips({
        sessionId: fixture.sessionId,
        preventedHalts: level.leaves.reduce((sum, leaf) => sum + leaf.count, 0),
        preventedHaltLeaves: level.leaves,
        leafTable: fixture.leafTable,
        changesRecorded: 0,
        diskBytes: 0,
      });
      const onActivate = vi.fn();
      render(() => <TaskHealthChips chips={chips} onActivate={onActivate} only="halts" />);
      fireEvent.click(screen.getByTestId('task-health-chip-halts-prevented'));
      const popup = await screen.findByTestId('halts-popup');
      log(`${level.name}: ${JSON.stringify(renderedRows(popup), null, 2)}`);
      expect(renderedRows(popup)).toEqual(level.rows);
      fireEvent.click(popup.querySelector('[data-halts-popup-row="openAnalytics"]')!);
      expect(onActivate).toHaveBeenCalledWith(chips.haltsPrevented.nav);
    });
  }
});
