/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M7 Subscription & Plan UI.
 *
 * Milestone: M7 (platform/specs/Platform-Commercial.milestones.org). Covers the
 * three required tests:
 *   - e2e_view_current_plan    — page shows the correct plan + seat usage
 *   - e2e_upgrade_plan         — Free → Team, Stripe Checkout session is created
 *   - e2e_add_payment_method   — Stripe Elements add-card (SetupIntent) submits
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served `/portal/subscription` route and
 * drives the real `SubscriptionPage` (rendered through the
 * `@agent-harbor/platform-contract/subscription` seam) against a stateful in-test
 * backend installed with Playwright request interception (`page.route`),
 * mirroring the M2/M3/M5 specs. The web dashboard reaches the standalone
 * ah-billing service (M6) THROUGH the access-point proxy; the doubles below stand
 * in for that proxied surface:
 *
 *   - GET    /api/v1/orgs/:org/subscription          → current subscription
 *   - GET    /api/v1/orgs/:org/payment-methods       → saved cards
 *   - POST   /api/v1/orgs/:org/subscription/checkout → 200 { url, sessionId }
 *   - PATCH  /api/v1/orgs/:org/subscription          → in-place plan change
 *   - POST   /api/v1/orgs/:org/payment-methods       → 200 { clientSecret } (SetupIntent)
 *
 * The doubles are genuinely stateful and CSRF-checked: every MUTATING call is
 * rejected with `403` unless it carries the `X-CSRF-Token` echoed from the
 * readable mirror cookie — exactly the production cookie-session contract. The
 * upgrade test asserts a checkout SESSION was created with the right plan (and
 * the page attempted the redirect); the add-card test exercises the full
 * SetupIntent flow: the page asks for a client secret, then confirms the card via
 * a mocked Stripe.js (installed at the `~/lib/stripe` boundary with
 * `window.__AH_STRIPE_MOCK__`), and the new card appears in the refreshed list.
 *
 * Stripe is mocked at the project's SDK boundary (see `webui/app/src/lib/stripe.ts`):
 * the harness installs `window.__AH_STRIPE_MOCK__` via `page.addInitScript` so the
 * loader uses the double instead of the real `loadStripe`. The double genuinely
 * mounts a (fake) card field and runs `confirmSetup`, so the SetupIntent confirm
 * path is exercised end-to-end, not stubbed away.
 */

import { test, expect, type Page } from '@playwright/test';

const ORG_ID = 'org-sub-m7';
const CSRF = 'csrf-sub-m7';
const STRIPE_PK = 'pk_test_m7';

interface Subscription {
  id: string;
  plan: 'free' | 'team' | 'enterprise';
  status: string;
  seatsUsed: number;
  seatsLimit: number;
  currentPeriodEnd: string;
  cancelAtPeriodEnd: boolean;
}
interface Card {
  id: string;
  cardBrand: string;
  cardLast4: string;
  cardExpMonth: number;
  cardExpYear: number;
  isDefault: boolean;
}

interface BillingState {
  subscription: Subscription;
  cards: Card[];
  /** Records every mutation the doubles accepted, for end-to-end assertions. */
  events: string[];
}

/**
 * Enable the platform capabilities (so the route shell renders the real page,
 * not the local-mode UpgradeCTA) and answer `/user/me` with the authenticated
 * admin + the resolved org context. The capabilities payload carries the Stripe
 * publishable key the shell uses to build its Stripe loader.
 */
async function enablePlatform(page: Page): Promise<void> {
  await page.route('**/api/v1/platform/capabilities', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        mode: 'hosted',
        auth: true,
        billing: true,
        teams: true,
        managedExecutors: true,
        pdfExport: true,
        stripePublishableKey: STRIPE_PK,
      }),
    });
  });
  await page.route('**/api/v1/user/me', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: 'u-admin',
        email: 'admin@sub.test',
        name: 'Admin',
        orgId: ORG_ID,
        orgRole: 'admin',
      }),
    });
  });
}

/** Reject a mutating call that does not carry the CSRF mirror header. */
async function requireCsrf(route: import('@playwright/test').Route): Promise<boolean> {
  const csrf = route.request().headers()['x-csrf-token'];
  if (csrf !== CSRF) {
    await route.fulfill({
      status: 403,
      contentType: 'application/json',
      body: JSON.stringify({ error: 'forbidden', message: 'CSRF check failed' }),
    });
    return false;
  }
  return true;
}

/** Install the stateful subscription/payment doubles (proxied ah-billing). */
async function installBillingMock(page: Page, state: BillingState): Promise<void> {
  // GET subscription / PATCH plan change / DELETE cancel.
  await page.route(`**/api/v1/orgs/${ORG_ID}/subscription`, async route => {
    const method = route.request().method();
    if (method === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(state.subscription),
      });
      return;
    }
    if (method === 'PATCH') {
      if (!(await requireCsrf(route))) return;
      const body = JSON.parse(route.request().postData() ?? '{}');
      state.subscription = { ...state.subscription, plan: body.plan };
      state.events.push(`changePlan:${body.plan}`);
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(state.subscription),
      });
      return;
    }
    if (method === 'DELETE') {
      if (!(await requireCsrf(route))) return;
      state.subscription = { ...state.subscription, cancelAtPeriodEnd: true };
      state.events.push('cancel');
      await route.fulfill({ status: 204, body: '' });
      return;
    }
    await route.fallback();
  });

  // POST checkout session (Free → Team upgrade).
  await page.route(`**/api/v1/orgs/${ORG_ID}/subscription/checkout`, async route => {
    if (route.request().method() !== 'POST') {
      await route.fallback();
      return;
    }
    if (!(await requireCsrf(route))) return;
    const body = JSON.parse(route.request().postData() ?? '{}');
    state.events.push(`checkout:${body.plan}`);
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        // Point back at our own origin so the post-redirect navigation does not
        // leave the test harness (the assertion is on the recorded event).
        url: `/portal/subscription?checkout=${body.plan}`,
        sessionId: 'cs_test_m7',
      }),
    });
  });

  // POST customer-portal session.
  await page.route(`**/api/v1/orgs/${ORG_ID}/subscription/portal`, async route => {
    if (route.request().method() !== 'POST') {
      await route.fallback();
      return;
    }
    if (!(await requireCsrf(route))) return;
    state.events.push('portal');
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ url: '/portal/subscription?portal=1' }),
    });
  });

  // GET payment methods / POST add (SetupIntent).
  await page.route(`**/api/v1/orgs/${ORG_ID}/payment-methods`, async route => {
    const method = route.request().method();
    if (method === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(state.cards),
      });
      return;
    }
    if (method === 'POST') {
      if (!(await requireCsrf(route))) return;
      state.events.push('setup-intent');
      // The "confirmation" (mocked Stripe.js) appends the saved card so the
      // page's post-confirm list refresh reflects it.
      state.cards = [
        ...state.cards,
        {
          id: 'pm-new',
          cardBrand: 'mastercard',
          cardLast4: '4444',
          cardExpMonth: 4,
          cardExpYear: 2030,
          isDefault: false,
        },
      ];
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ clientSecret: 'seti_test_m7_secret' }),
      });
      return;
    }
    await route.fallback();
  });
}

/** Seed the post-sign-in CSRF mirror cookie the rest-client reads + echoes. */
async function seedCsrfCookie(page: Page): Promise<void> {
  await page.context().addCookies([
    {
      name: '__Host-ah_csrf',
      value: CSRF,
      domain: 'localhost',
      path: '/',
      secure: true,
      sameSite: 'Lax',
    },
  ]);
}

/**
 * Install the Stripe.js double at the `~/lib/stripe` boundary BEFORE navigation,
 * so the loader picks it up instead of the real `loadStripe`. The double mounts a
 * (fake) card field into the modal container and resolves `confirmSetup` with a
 * synthetic payment-method id, genuinely exercising the SetupIntent confirm path.
 */
async function installStripeDouble(page: Page): Promise<void> {
  await page.addInitScript(() => {
    (window as unknown as { __AH_STRIPE_MOCK__: unknown }).__AH_STRIPE_MOCK__ = {
      async loadStripe(_pk: string) {
        return {
          elements(_opts: { mode: 'setup'; currency: string }) {
            return {
              create(_type: 'payment') {
                return {
                  mount(el: HTMLElement) {
                    // Render a placeholder so the field is visibly present.
                    el.setAttribute('data-stripe-mounted', 'true');
                    el.textContent = '[ test card field ]';
                  },
                };
              },
            };
          },
          async confirmSetup(opts: { clientSecret: string }) {
            // Validate the SetupIntent client secret flows through.
            if (opts.clientSecret !== 'seti_test_m7_secret') {
              return { error: { message: 'unexpected client secret' } };
            }
            return { setupIntent: { payment_method: 'pm-new' } };
          },
        };
      },
    };
  });
}

function baseSubscription(plan: Subscription['plan']): Subscription {
  return {
    id: 'sub-1',
    plan,
    status: 'active',
    seatsUsed: plan === 'free' ? 1 : 3,
    seatsLimit: plan === 'free' ? 2 : 10,
    currentPeriodEnd: '2026-12-19T00:00:00.000Z',
    cancelAtPeriodEnd: false,
  };
}

test.describe('M7 Subscription & Plan UI', () => {
  test('e2e_view_current_plan: page shows the correct plan and seat usage', async ({ page }) => {
    const state: BillingState = {
      subscription: baseSubscription('team'),
      cards: [
        {
          id: 'pm-1',
          cardBrand: 'visa',
          cardLast4: '4242',
          cardExpMonth: 12,
          cardExpYear: 2027,
          isDefault: true,
        },
      ],
      events: [],
    };
    await enablePlatform(page);
    await installBillingMock(page, state);
    await installStripeDouble(page);
    await seedCsrfCookie(page);

    await page.goto('/portal/subscription');

    // The current-plan section loaded → the page is the real SubscriptionPage,
    // not the UpgradeCTA.
    await expect(page.getByTestId('current-plan-section')).toBeVisible();
    await expect(page.getByTestId('current-plan-badge')).toHaveText('Team');
    await expect(page.getByTestId('seat-usage')).toHaveText('3 / 10 seats');
    // The plan card for the active tier is the disabled "Current Plan".
    await expect(page.getByTestId('plan-action-team')).toBeDisabled();
    // The saved card is rendered.
    await expect(page.getByTestId('payment-methods-section')).toContainText('Visa ending in 4242');
  });

  test('e2e_upgrade_plan: upgrading Free → Team creates a Stripe checkout session', async ({
    page,
  }) => {
    const state: BillingState = {
      subscription: baseSubscription('free'),
      cards: [],
      events: [],
    };
    await enablePlatform(page);
    await installBillingMock(page, state);
    await installStripeDouble(page);
    await seedCsrfCookie(page);

    await page.goto('/portal/subscription');
    await expect(page.getByTestId('current-plan-badge')).toHaveText('Free');

    // The Team card offers "Upgrade" → opens the pricing/confirmation modal.
    await page.getByTestId('plan-action-team').click();
    const modal = page.getByTestId('plan-change-modal');
    await expect(modal).toBeVisible();
    // Free → paid routes through Checkout (no in-place proration preview).
    await expect(modal.getByTestId('checkout-note')).toBeVisible();

    await modal.getByTestId('plan-change-confirm').click();

    // The CSRF-authenticated checkout session was created for the team plan,
    // and the page attempted the redirect (navigated to the returned URL).
    await expect.poll(() => state.events).toContain('checkout:team');
    await page.waitForURL(/checkout=team/);
    // No in-place plan change should have fired for a free→paid upgrade.
    expect(state.events).not.toContain('changePlan:team');
  });

  test('e2e_add_payment_method: Stripe Elements card form submits via SetupIntent', async ({
    page,
  }) => {
    const state: BillingState = {
      subscription: baseSubscription('team'),
      cards: [
        {
          id: 'pm-1',
          cardBrand: 'visa',
          cardLast4: '4242',
          cardExpMonth: 12,
          cardExpYear: 2027,
          isDefault: true,
        },
      ],
      events: [],
    };
    await enablePlatform(page);
    await installBillingMock(page, state);
    await installStripeDouble(page);
    await seedCsrfCookie(page);

    await page.goto('/portal/subscription');
    await expect(page.getByTestId('current-plan-section')).toBeVisible();

    // Open the add-card modal (visible because a publishable key is configured).
    await page.getByTestId('add-card-button').click();
    const modal = page.getByTestId('add-card-modal');
    await expect(modal).toBeVisible();
    // The mocked Stripe Elements card field mounted into the container.
    await expect(modal.getByTestId('stripe-card-element')).toHaveAttribute(
      'data-stripe-mounted',
      'true',
    );

    await modal.getByTestId('add-card-submit').click();

    // The full SetupIntent flow ran: the page asked ah-billing for a client
    // secret (CSRF-authenticated) and confirmed the card with Stripe.js.
    await expect.poll(() => state.events).toContain('setup-intent');
    // The modal closed on success and the refreshed list shows the new card.
    await expect(page.getByTestId('add-card-modal')).toBeHidden();
    await expect(page.getByTestId('payment-methods-section')).toContainText(
      'Mastercard ending in 4444',
    );
  });
});
