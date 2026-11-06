/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WSIGN-AREQ2 (specs/WebUI-PRD.md): a visual regression baseline of the hub's
 * sign-in pages on `SignInShell`, per theme. Each state's Storybook story
 * (`webui/app/src/stories/SignIn.stories.tsx`) is rendered by the served
 * Storybook (`STORYBOOK_URL`, default http://localhost:6006) at a desktop and a
 * phone width, in the dark and the light theme, and compared with its baseline
 * PNG (`toMatchSnapshot`, the mechanism `visual-regression.spec.ts` uses).
 *
 * Nothing is mocked: the stories draw the pure Views with fixed props, so no
 * request is made and no timer runs, and the screenshot is the real browser's.
 *
 * Generate or refresh the baselines after an intended change:
 *   (serve Storybook) then, from webui/e2e-tests:
 *   npx playwright test tests/sign-in/e2e_sign_in_shell_visual.spec.ts \
 *     --project=sign-in-tests --update-snapshots=all
 */

import { expect, test, type Page } from '@playwright/test';

const STORYBOOK_URL = process.env['STORYBOOK_URL'] ?? 'http://localhost:6006';

test.skip(
  ({ browserName }) => browserName !== 'chromium',
  'Visual snapshots are Chromium baselines',
);

/** The stories under test, by their Storybook id suffix. */
const STATES = [
  'default',
  'busy',
  'wrong-password',
  'throttled',
  'throttled-long',
  'no-password-set',
  'unreachable',
  'plain-http-warning',
  'passkey-only-notice',
  'both-factors-passkey-prompt',
  'passkey-page',
  'passkey-page-both-factors',
  'passkey-insecure-origin',
] as const;

const THEMES = ['dark', 'light'] as const;

const SIZES = {
  desktop: { width: 1280, height: 800 },
  phone: { width: 390, height: 844 },
} as const;

/** Render `storyId` in `theme` and wait until it has drawn and its fonts loaded. */
async function openStory(page: Page, storyId: string, theme: string): Promise<void> {
  const url = `${STORYBOOK_URL}/iframe.html?id=${encodeURIComponent(storyId)}&viewMode=story&globals=theme:${theme}`;
  await page.goto(url);
  await page.waitForFunction(
    () => (document.getElementById('storybook-root')?.children.length ?? 0) > 0,
    { timeout: 15_000 },
  );
  await page.locator('[data-testid="sign-in-shell"]').waitFor({ state: 'visible' });
  await page.evaluate(() => document.fonts.ready);
  // The shell has no animation; the focus ring of the autofocused field is
  // part of the design, so it is captured as the user sees it.
}

for (const theme of THEMES) {
  for (const [sizeName, size] of Object.entries(SIZES)) {
    for (const state of STATES) {
      test(`test_visual_sign_in_${state}_${theme}_${sizeName}`, async ({ page }) => {
        await page.setViewportSize(size);
        await openStory(page, `sign-in-password--${state}`, theme);
        // The page never scrolls sideways: the card fits the phone's gutter.
        const overflow = await page.evaluate(
          () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
        );
        expect(overflow).toBeLessThanOrEqual(0);
        expect(await page.screenshot({ fullPage: true })).toMatchSnapshot(
          `sign-in-${state}-${theme}-${sizeName}.png`,
          // A few pixels of tolerance only: a ratio (say 1 %) lets a changed word
          // pass as a match, so `--update-snapshots` would keep a stale baseline.
          { maxDiffPixels: 20 },
        );
      });
    }
  }
}
