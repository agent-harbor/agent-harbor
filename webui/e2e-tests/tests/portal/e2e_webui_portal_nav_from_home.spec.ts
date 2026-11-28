/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Account-Limits-Dashboard AL47 — every portal page is reachable from the app's
 * home screen (specs/WebUI-PRD.md § "Portal navigation from the home screen").
 *
 * The tasks view (`/`) runs in a real browser against the SSR dev server and
 * the mock REST server. The top bar's menu (the hamburger menu of
 * b90cd4cd3, TDP-AREQ6 and TDP-AREQ8, which holds every destination of the
 * app) is opened with the mouse and with the keyboard; the portal pages are the
 * entries of its titled sections ("Portal" and the portal sidebar's other
 * sections), and each is followed to its page. The
 * bar itself no longer carries a "Portal pages" button.
 *
 * The deployment mode is chosen by answering
 * `GET /api/v1/platform/capabilities` in the browser (`page.route`), the same
 * harness `platform-nav-items.spec.ts` uses for the portal sidebar: the mock
 * server always reports local mode, and no hosted control plane runs in this
 * harness. The hosted run also answers `/api/v1/user/me` with an invented
 * user, so the hosted sign-in gate lets the portal pages render. Nothing else
 * is replaced; the pages themselves load against the mock server.
 */

import { test, expect, type Page } from '@playwright/test';

const LOCAL = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

const HOSTED_EVERYTHING = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  byoExecutors: true,
  orgAccess: true,
  pdfExport: true,
};

/** Every portal page, in the portal sidebar's order (`nav-registry.ts`). */
const ALL_PAGES: Array<[name: string, path: string]> = [
  ['Dashboard', '/portal'],
  ['API Keys', '/portal/api-keys'],
  ['Credentials', '/portal/credentials'],
  ['Account limits', '/portal/account-limits'],
  ['Usage', '/portal/usage'],
  ['Documentation', '/portal/docs'],
  ['Support', '/portal/support'],
  ['Billing', '/portal/billing'],
  ['Team', '/portal/team'],
  ['Teams', '/portal/team-management'],
  ['Settings', '/portal/settings'],
  ['Org & People', '/portal/org-config'],
  ['Executors', '/portal/executors'],
  ['Subscription', '/portal/subscription'],
  ['Marketplace', '/portal/marketplace'],
];

const LOCAL_PAGES = ALL_PAGES.filter(([name]) =>
  ['Credentials', 'Account limits', 'Documentation'].includes(name),
);

async function useCapabilities(page: Page, capabilities: Record<string, unknown>): Promise<void> {
  await page.route('**/api/v1/platform/capabilities', route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(capabilities),
    }),
  );
  if (capabilities.mode !== 'local') {
    await page.route('**/api/v1/user/me', route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ id: 'u-al47', email: 'al47@example.invalid', name: 'AL47' }),
      }),
    );
  }
}

const menuButton = (page: Page) => page.getByRole('banner').getByRole('button', { name: 'Menu' });
const menuPanel = (page: Page) => page.getByTestId('nav-hamburger-menu-panel');
/**
 * The portal pages: the entries of the menu's titled sections, in order ("Portal"
 * first, then the portal sidebar's other sections). The app's own destinations
 * are the untitled section above them.
 */
const portalList = (page: Page) => menuPanel(page).locator('ul[aria-labelledby]');

async function openHome(page: Page): Promise<void> {
  // In the hosted run, the page just opened may still be redirecting to the
  // sign-in page (see the hosted test), which aborts a navigation started at
  // the same moment; start it again once that one has settled.
  await expect(async () => {
    await page.goto('/');
  }).toPass({ timeout: 30_000 });
  await expect(menuButton(page)).toBeVisible({ timeout: 30_000 });
}

async function expectMenuEntries(page: Page, pages: Array<[string, string]>): Promise<void> {
  // The capabilities resolve after the first paint; wait for the final list.
  await expect(async () => {
    if ((await menuButton(page).getAttribute('aria-expanded')) !== 'true') {
      await menuButton(page).click();
    }
    await expect(portalList(page).getByRole('link')).toHaveText(
      pages.map(([name]) => name),
      { timeout: 1_000 },
    );
  }).toPass({ timeout: 30_000 });
  for (const [name, path] of pages) {
    await expect(portalList(page).getByRole('link', { name, exact: true })).toHaveAttribute(
      'href',
      path,
    );
  }
}

test.describe('Portal navigation from the home screen (AL47)', () => {
  test.describe.configure({ mode: 'serial' });
  test.setTimeout(180_000);

  test('local mode: the menu lists exactly the local portal pages and each opens', async ({
    page,
  }) => {
    await useCapabilities(page, LOCAL);
    await openHome(page);
    await expectMenuEntries(page, LOCAL_PAGES);

    for (const [name, path] of LOCAL_PAGES) {
      await openHome(page);
      await expectMenuEntries(page, LOCAL_PAGES);
      await portalList(page).getByRole('link', { name, exact: true }).click();
      await expect(page).toHaveURL(new RegExp(`${path.replace(/\//g, '\\/')}$`));
      await expect(menuPanel(page)).toHaveCount(0);
    }
  });

  test('a hosted deployment with every capability lists and opens every portal page', async ({
    page,
  }) => {
    await useCapabilities(page, HOSTED_EVERYTHING);
    await openHome(page);
    await expectMenuEntries(page, ALL_PAGES);

    for (const [name, path] of ALL_PAGES) {
      await openHome(page);
      await expectMenuEntries(page, ALL_PAGES);
      await portalList(page).getByRole('link', { name, exact: true }).click();
      // The entry navigates to its page. The mock server has no hosted
      // session for this browser, so a page whose data request it refuses
      // (401) is sent on to the hosted sign-in page with that page as `next`;
      // that is the page's own sign-in gate, and still proves the entry
      // reached it.
      await expect(page).toHaveURL(
        url =>
          url.pathname === path ||
          (url.pathname === '/auth/login' && url.searchParams.get('next') === path),
      );
    }
  });

  test('the menu opens and moves with the keyboard and closes on Escape', async ({ page }) => {
    await useCapabilities(page, LOCAL);
    await openHome(page);
    await expectMenuEntries(page, LOCAL_PAGES);
    await page.keyboard.press('Escape');
    await expect(menuPanel(page)).toHaveCount(0);
    await expect(menuButton(page)).toBeFocused();

    // ArrowDown opens the menu onto its first entry (an app destination) and then
    // moves down; End goes to the last entry, which is the last portal page.
    await page.keyboard.press('ArrowDown');
    const links = menuPanel(page).getByRole('link');
    await expect(links.first()).toBeFocused();
    await page.keyboard.press('ArrowDown');
    await expect(links.nth(1)).toBeFocused();
    await page.keyboard.press('End');
    await expect(links.last()).toBeFocused();
    await expect(links.last()).toHaveText(LOCAL_PAGES[LOCAL_PAGES.length - 1]![0]);
    await page.keyboard.press('Escape');
    await expect(menuPanel(page)).toHaveCount(0);
    await expect(menuButton(page)).toBeFocused();

    // Enter on the button opens it; Enter on an entry follows it.
    await page.keyboard.press('Enter');
    await expect(menuPanel(page)).toBeVisible();
    await page.keyboard.press('Tab');
    await expect(links.first()).toBeFocused();
    await page.keyboard.press('End');
    await expect(links.last()).toBeFocused();
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(
      new RegExp(`${LOCAL_PAGES[LOCAL_PAGES.length - 1]![1].replace(/\//g, '\\/')}$`),
    );
  });

  test('on a phone-width screen the menu fits the viewport', async ({ page }) => {
    await page.setViewportSize({ width: 375, height: 740 });
    await useCapabilities(page, HOSTED_EVERYTHING);
    await openHome(page);
    await expectMenuEntries(page, ALL_PAGES);
    const box = await menuPanel(page).boundingBox();
    expect(box).not.toBeNull();
    expect(box!.x).toBeGreaterThanOrEqual(0);
    expect(box!.x + box!.width).toBeLessThanOrEqual(375);
    // A long list scrolls inside the panel instead of running off the screen.
    expect(box!.y + box!.height).toBeLessThanOrEqual(740);
    await portalList(page).getByRole('link', { name: 'Marketplace', exact: true }).click();
    await expect(page).toHaveURL(
      url =>
        url.pathname === '/portal/marketplace' ||
        (url.pathname === '/auth/login' && url.searchParams.get('next') === '/portal/marketplace'),
    );
  });
});
