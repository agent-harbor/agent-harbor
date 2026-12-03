/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PHN-M1's narrow-screen layout (milestones/2026-11-27-Agent-Harbor-Phone.milestones.org):
 * the shell on a phone, as specs/WebUI-PRD.md WUI-PHONE-AREQ1 specifies it
 * (with top-bar.md TOP-70 to TOP-72, status-bar.md STAT-29).
 *
 * `phn_m1_phone_shell`, on the Pixel 7 and iPhone 13 profiles of a signed-in
 * workstation WebUI:
 * - the viewport meta has `viewport-fit=cover` and
 *   `interactive-widget=resizes-content`;
 * - at 320 px and at the profile's own width the document is no wider than
 *   the viewport on the home, task-details, notes and settings pages, also
 *   with a sidebar overlay open and with a question form open;
 * - on the coarse pointer of a phone, each control of the top bar, the status
 *   bar and an open overlay has a box of at least 44 px, and no two overlap;
 *   the status bar is 44 px tall;
 * - a sidebar toggle opens its overlay and Escape closes it;
 * - a dialog's controls (the composer's Launch options) are 44 px too, and
 *   the page does not scroll sideways with it open;
 * - on the task-details page, the top bar's controls, and the row and
 *   controls of an open question form (TDP-AREQ22), are 44 px;
 * - with safe-area insets set (`--safe-area-inset-*`, the tokens the shell
 *   reads `env(safe-area-inset-*)` into), the top band (`data-shell-band="top"`)
 *   pads its top and the bottom band its bottom by them, once: the page
 *   between them does not;
 * - with the on-screen keyboard up (360 × 640), the bottom band hides but a
 *   live call's bar stays in its compact form (the microphone toggle shown,
 *   the title, indicator and time hidden), its controls 44 px, lifted by the
 *   keyboard's height where the layout does not shrink (Safari); an ended
 *   call's bar hides with the band.
 *
 * Nothing is stubbed but the agent: a real workstation daemon serving the CSR
 * build, a real emulated phone. The coding agent is a stand-in script that
 * idles, because the check is of the page, not of an agent; its question is
 * posted through the daemon's real REST API. The insets are set through the shell's own tokens because
 * no desktop browser has a notch (the same way the stories show them).
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test, type Page } from '@playwright/test';

import { TestLog, ensure, removeRoot, startWorkstation, tempRoot } from '../shf-m14/fleet-harness';

const TOUCH_TARGET = 44;

/**
 * A stand-in agent: it answers `--version` like Claude Code and otherwise
 * idles in its terminal, so the session stays running while the task page
 * is checked. The question it "asks" is posted through the REST API.
 */
const STAND_IN_AGENT = `#!/usr/bin/env python3
import sys, time
if len(sys.argv) > 1 and sys.argv[1] == '--version':
    print('1.0.0 (Claude Code)')
    sys.exit(0)
print('ready', flush=True)
while True:
    time.sleep(60)
`;

async function open(page: Page, url: string) {
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
    timeout: 120_000,
  });
  // Hydration can finish before the signed-in shell replaces the loading
  // screen; on a loaded host the bands were measured before they existed
  // (2026-12-03). Every check here is of the shell, so wait for it.
  await expect(page.locator('[data-shell-band="top"]')).toBeAttached({ timeout: 120_000 });
  await expect(page.locator('#main')).toBeAttached({ timeout: 120_000 });
}

/** Whether the page scrolls sideways. */
const scrollsSideways = (page: Page) =>
  page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1);

/**
 * The boxes of the visible, enabled controls inside `selector`, each as its
 * hit area: the control's own box (the shared touch-target utility grows the
 * box, not a pseudo-element), or for a field inside its label, the label's.
 */
function controlBoxes(page: Page, selector: string) {
  return page.evaluate(sel => {
    const root = document.querySelector(sel);
    if (!root) return null;
    return (
      [...root.querySelectorAll<HTMLElement>('button, a[href], input, [role="button"]')]
        .filter(el => {
          const r = el.getBoundingClientRect();
          const style = getComputedStyle(el);
          return (
            r.width > 0 && r.height > 0 && style.visibility !== 'hidden' && !el.closest('[inert]')
          );
        })
        // A field inside its label is hit through the label: measure that.
        .map(el =>
          el.tagName === 'INPUT' && el.parentElement?.tagName === 'LABEL' ? el.parentElement : el,
        )
        .map(el => {
          const r = el.getBoundingClientRect();
          return {
            name:
              el.getAttribute('aria-label') || el.textContent?.trim().slice(0, 30) || el.tagName,
            x: r.x,
            y: r.y,
            w: r.width,
            h: r.height,
          };
        })
    );
  }, selector);
}

function expectTouchTargets(
  boxes: { name: string; x: number; y: number; w: number; h: number }[],
  where: string,
) {
  for (const b of boxes) {
    expect(b.w, `${where}: ${b.name} width`).toBeGreaterThanOrEqual(TOUCH_TARGET - 0.5);
    expect(b.h, `${where}: ${b.name} height`).toBeGreaterThanOrEqual(TOUCH_TARGET - 0.5);
  }
  for (let i = 0; i < boxes.length; i += 1) {
    for (let j = i + 1; j < boxes.length; j += 1) {
      const a = boxes[i]!;
      const b = boxes[j]!;
      const overlap =
        a.x < b.x + b.w - 0.5 &&
        b.x < a.x + a.w - 0.5 &&
        a.y < b.y + b.h - 0.5 &&
        b.y < a.y + a.h - 0.5;
      expect(overlap, `${where}: ${a.name} overlaps ${b.name}`).toBe(false);
    }
  }
}

test('phn_m1_phone_shell', async ({ page }, testInfo) => {
  testInfo.setTimeout(600_000);
  const log = new TestLog('phn_m1_phone_shell', 'phone-pwa');
  const root = tempRoot('phone-pwa-shell');
  let workstation: Awaited<ReturnType<typeof startWorkstation>> | undefined;
  try {
    const binDir = path.join(root, 'bin');
    fs.mkdirSync(binDir, { recursive: true });
    fs.writeFileSync(path.join(binDir, 'claude'), STAND_IN_AGENT, { mode: 0o755 });
    workstation = await startWorkstation(root, undefined, log, {
      PATH: `${binDir}:${process.env.PATH ?? ''}`,
      AH_CLAUDE_BINARY: path.join(binDir, 'claude'),
      ANTHROPIC_API_KEY: 'sk-ant-phone-shell-stand-in-not-a-key',
    });
    const base = workstation.restUrl;

    // A running session with a question waiting (TDP-AREQ22): an options
    // request, which the page draws with its own controls.
    const created = await fetch(`${base}/api/v1/tasks`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: 'Phone shell probe',
        repo: { mode: 'none' },
        runtime: { type: 'local' },
        agents: [{ type: 'claude', version: 'latest' }],
        output: { format: 'text', flavor: 'native' },
      }),
    });
    ensure(created.ok, `the daemon creates the task (${created.status})`, log);
    const task = (await created.json()) as {
      task_id?: string;
      taskId?: string;
      session_ids?: string[];
      sessionIds?: string[];
    };
    const sessionId = (task.session_ids ?? task.sessionIds ?? [])[0];
    ensure(sessionId, 'the daemon names the session', log);
    const taskId = task.task_id ?? task.taskId ?? sessionId;
    const asked = await fetch(`${base}/api/v1/tasks/${taskId}/feedback`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        type: 'options',
        question: 'Which database should the migration target?',
        sessionId,
        options: [
          { id: 'pg', label: 'PostgreSQL' },
          { id: 'sqlite', label: 'SQLite' },
        ],
      }),
    });
    ensure(asked.ok, `the daemon records the question (${asked.status})`, log);
    const questionId = ((await asked.json()) as { id: string }).id;
    await page.goto(await workstation.loginUrl());
    await open(page, `${base}/`);

    // The viewport meta lets the installed app run edge to edge and shrinks
    // the layout above the on-screen keyboard.
    // Every viewport tag (the CSR document's and the app's <Meta>) says so.
    const viewports = await page
      .locator('meta[name="viewport"]')
      .evaluateAll(metas => metas.map(m => m.getAttribute('content') ?? ''));
    expect(viewports.length).toBeGreaterThan(0);
    for (const viewport of viewports) {
      expect(viewport).toContain('viewport-fit=cover');
      expect(viewport).toContain('interactive-widget=resizes-content');
    }

    const profileWidth = page.viewportSize()!.width;
    for (const width of [320, profileWidth]) {
      await page.setViewportSize({ width, height: 700 });
      for (const pagePath of ['/', `/tasks/${taskId}`, '/notes/new', '/settings']) {
        await open(page, `${base}${pagePath}`);
        expect(await scrollsSideways(page), `${pagePath} at ${width} px`).toBe(false);
      }
    }

    await page.setViewportSize({ width: profileWidth, height: 800 });
    await open(page, `${base}/`);

    // Touch targets: the top bar and the status bar.
    // The home page draws the task page's top bar (PageTopBar) in place of the
    // shell's Navbar; either is "the top bar". The page's route loads after
    // the shell, so wait until its bar is drawn.
    const barSelector =
      '[data-testid="home-top-bar"], [data-testid="task-details-header"], [data-testid="navbar"]';
    await expect(page.locator(barSelector).first()).toBeVisible({ timeout: 60_000 });
    const topBar = await controlBoxes(page, barSelector);
    expect(topBar, 'the top bar').not.toBeNull();
    log.record(`top bar controls: ${JSON.stringify(topBar)}`);
    expectTouchTargets(topBar!, 'top bar');
    const footer = page.getByTestId('app-footer');
    expect((await footer.boundingBox())!.height).toBeGreaterThanOrEqual(TOUCH_TARGET - 0.5);
    expectTouchTargets((await controlBoxes(page, '[data-testid="app-footer"]'))!, 'status bar');

    // A sidebar toggle opens its overlay; its controls are touch targets; the
    // page does not scroll sideways; Escape closes it.
    await page.getByTestId('task-details-left-sidebar-toggle').click();
    const close = page.getByTestId('task-details-left-overlay-close');
    await expect(close).toBeVisible();
    expect(await scrollsSideways(page), 'with the overlay open').toBe(false);
    const closeBox = (await close.boundingBox())!;
    expect(closeBox.width).toBeGreaterThanOrEqual(TOUCH_TARGET - 0.5);
    expect(closeBox.height).toBeGreaterThanOrEqual(TOUCH_TARGET - 0.5);
    await page.keyboard.press('Escape');
    await expect(close).toBeHidden();

    // A dialog (POP): the home composer's Launch options. Its controls are
    // touch targets too, and the page still does not scroll sideways.
    await page.getByRole('button', { name: 'Launch options' }).click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();
    expect(await scrollsSideways(page), 'with a dialog open').toBe(false);
    const dialogBoxes = await page.evaluate(() => {
      const d = document.querySelector('[role="dialog"]');
      if (!d) return null;
      return [...d.querySelectorAll<HTMLElement>('button, a[href], [role="radio"], [role="tab"]')]
        .filter(el => el.getBoundingClientRect().width > 0)
        .map(el => {
          const r = el.getBoundingClientRect();
          return {
            name:
              el.getAttribute('aria-label') || el.textContent?.trim().slice(0, 30) || el.tagName,
            w: r.width,
            h: r.height,
          };
        });
    });
    log.record(`dialog controls: ${JSON.stringify(dialogBoxes)}`);
    expect(dialogBoxes?.length ?? 0).toBeGreaterThan(0);
    for (const b of dialogBoxes!) {
      expect(b.w, `dialog: ${b.name} width`).toBeGreaterThanOrEqual(TOUCH_TARGET - 0.5);
      expect(b.h, `dialog: ${b.name} height`).toBeGreaterThanOrEqual(TOUCH_TARGET - 0.5);
    }
    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();

    // The task-details page: its top bar, and its question form open. The
    // row and every control of the grown form are touch targets, and the
    // page does not scroll sideways with it open (TDP-AREQ22).
    for (const width of [320, profileWidth]) {
      await page.setViewportSize({ width, height: 800 });
      await open(page, `${base}/tasks/${taskId}`);
      const row = page.getByTestId(`feedback-request-${questionId}`).first();
      await expect(row).toBeVisible({ timeout: 60_000 });
      if (width === profileWidth) {
        const taskBar = await controlBoxes(page, barSelector);
        log.record(`task page top bar controls: ${JSON.stringify(taskBar)}`);
        expectTouchTargets(taskBar!, 'task page top bar');
      }
      if ((await row.getAttribute('aria-expanded')) !== 'true') await row.click();
      await expect(row).toHaveAttribute('aria-expanded', 'true');
      const form = page.getByTestId(`feedback-request-body-${questionId}`).first();
      await expect(form).toBeVisible();
      expect(await scrollsSideways(page), `a question form open at ${width} px`).toBe(false);
      const formBoxes = await controlBoxes(page, '[data-testid="feedback-requests-slot"]');
      log.record(`question form controls at ${width} px: ${JSON.stringify(formBoxes)}`);
      expect(formBoxes?.length ?? 0).toBeGreaterThan(1);
      for (const b of formBoxes!) {
        expect(b.w, `question form: ${b.name} width`).toBeGreaterThanOrEqual(TOUCH_TARGET - 0.5);
        expect(b.h, `question form: ${b.name} height`).toBeGreaterThanOrEqual(TOUCH_TARGET - 0.5);
      }
    }
    await page.setViewportSize({ width: profileWidth, height: 800 });
    await open(page, `${base}/`);

    // Safe areas: the bars pad by the insets, once.
    await page.evaluate(() => {
      const s = document.documentElement.style;
      s.setProperty('--safe-area-inset-top', '47px');
      s.setProperty('--safe-area-inset-bottom', '34px');
    });
    const pad = await page.evaluate(() => {
      const px = (el: Element | null, side: string) =>
        el ? parseFloat(getComputedStyle(el).getPropertyValue(`padding-${side}`)) : NaN;
      return {
        topBar: px(document.querySelector('[data-shell-band="top"]'), 'top'),
        footer: px(document.querySelector('[data-shell-band="bottom"]'), 'bottom'),
        mainTop: px(document.querySelector('#main'), 'top'),
        mainBottom: px(document.querySelector('#main'), 'bottom'),
      };
    });
    log.record(`padding with insets: ${JSON.stringify(pad)}`);
    expect(pad.topBar).toBeGreaterThanOrEqual(47);
    expect(pad.footer).toBeGreaterThanOrEqual(34);
    expect(pad.mainTop).toBe(0);
    expect(pad.mainBottom).toBe(0);

    // The on-screen keyboard: the bottom band steps aside, but a live call's
    // bar stays on the keyboard's top edge (WUI-PHONE-AREQ1, WCALL-AREQ4).
    // No headless browser raises a keyboard, so the test sets what
    // lib/keyboard.ts sets (`data-keyboard-open`, `--keyboard-inset`), and
    // puts a stand-in call bar into the band's real call row: starting a call
    // needs the calls' stand-in, which only the stories have.
    await page.setViewportSize({ width: 360, height: 640 });
    const callRow = page.locator('[data-testid="app-shell-band"]');
    await expect(callRow).toHaveCount(1);
    await callRow.evaluate(row => {
      const bar = document.createElement('div');
      bar.setAttribute('data-testid', 'call-bar');
      bar.setAttribute('data-call-live', '');
      bar.style.height = '36px';
      bar.style.display = 'flex';
      // The parts CallBar marks (WCALL-AREQ4's compact form): the full-size
      // ones, and the microphone toggle drawn hidden until the keyboard is up.
      bar.innerHTML =
        '<span data-call-bar-full>The fes-m13 landing failed twice</span>' +
        '<span>Listening</span>' +
        '<span data-call-bar-full>Mic on</span>' +
        '<button type="button" class="hidden" data-call-bar-compact' +
        ' data-testid="call-bar-mute" aria-pressed="false">Mic on</button>' +
        '<span data-call-bar-full>0:42</span>' +
        '<button type="button">Open call</button>' +
        '<button type="button">Hang up</button>';
      row.append(bar);
    });
    const statusBar = page.locator('[data-shell-band="bottom"] [data-testid="app-footer"]');
    const callBar = page.locator('[data-testid="call-bar"]');
    await expect(statusBar).toBeVisible();
    const mute = page.getByTestId('call-bar-mute');
    const fullParts = callBar.locator('[data-call-bar-full]');
    await expect(mute).toBeHidden();
    await expect(fullParts.first()).toBeVisible();
    const barTop = async () => (await callBar.boundingBox())?.y ?? NaN;
    await page.evaluate(() => document.documentElement.setAttribute('data-keyboard-open', ''));
    await expect(statusBar).toBeHidden();
    await expect(callBar).toBeVisible();
    await expect(callBar.getByRole('button', { name: 'Hang up' })).toBeVisible();
    // The compact form: the microphone toggle shows, the full-size parts hide.
    await expect(mute).toBeVisible();
    for (const part of await fullParts.all()) await expect(part).toBeHidden();
    // Its controls are touch targets, and it fits a 360 px phone.
    expectTouchTargets((await controlBoxes(page, '[data-testid="call-bar"]'))!, 'call bar');
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
      360,
    );
    // Over the keyboard the home indicator is hidden: no inset padding.
    expect(
      await page.evaluate(() =>
        parseFloat(
          getComputedStyle(document.querySelector('[data-shell-band="bottom"]')!).paddingBottom,
        ),
      ),
    ).toBe(0);
    // Safari's layout viewport does not shrink: the bar is lifted by the keyboard.
    // Its place with the keyboard up and no lift (the layout shrank, Chrome).
    const openY = await barTop();
    await page.evaluate(() =>
      document.documentElement.style.setProperty('--keyboard-inset', '300px'),
    );
    // The lift animates at the motion tokens' pace: wait for it to settle.
    await expect
      .poll(async () => openY - (await barTop()), { timeout: 5_000 })
      .toBeGreaterThanOrEqual(299);
    log.record(`call bar y: keyboard up ${openY}, lifted ${await barTop()}`);
    // An ended call's bar hides with the band.
    await callBar.evaluate(bar => bar.removeAttribute('data-call-live'));
    await expect(callBar).toBeHidden();
    await page.evaluate(() => {
      document.documentElement.removeAttribute('data-keyboard-open');
      document.documentElement.style.removeProperty('--keyboard-inset');
    });
    await expect(statusBar).toBeVisible();
  } finally {
    await workstation?.proc.stop();
    removeRoot(root);
  }
});
