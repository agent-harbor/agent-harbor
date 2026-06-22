/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M5 Team Management UI.
 *
 * Milestone: M5 (platform/specs/Platform-Commercial.milestones.org). Covers the
 * four required tests:
 *   - e2e_invite_member        — admin invites by email → appears in pending list
 *   - e2e_change_member_role   — admin changes a member from viewer to operator
 *   - e2e_remove_member        — admin removes a member with confirmation
 *   - e2e_seat_limit_warning   — invite button disabled + warning at the seat limit
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served `/portal/team` route and drives
 * the real `TeamPage` (rendered through the `@agent-harbor/platform-contract/team`
 * seam) against a stateful in-test backend installed with Playwright request
 * interception (`page.route`), mirroring the M2/M3 specs. The wire shapes match
 * the M4 backend handlers
 * (`platform/crates/ah-platform-api/src/{team_handlers,invitation_handlers}.rs`):
 *
 *   - GET    /api/v1/orgs/:org/members            → roster (MemberResponse[])
 *   - PATCH  /api/v1/orgs/:org/members/:user      → change role (MemberResponse)
 *   - DELETE /api/v1/orgs/:org/members/:user      → 204 remove
 *   - GET    /api/v1/orgs/:org/team/invitations   → pending invitations
 *   - POST   /api/v1/orgs/:org/team/invitations   → 201 created invitation
 *
 * The doubles are genuinely stateful: the invited address is appended to the
 * pending list (and a re-GET reflects it), a role PATCH mutates the in-memory
 * member, a DELETE drops it, and every MUTATING call is rejected with `403`
 * unless it carries the `X-CSRF-Token` echoed from the readable mirror cookie —
 * exactly the production cookie-session contract. The seat-limit case sets
 * `plan_seats_limit` so members + pending already fill the plan, proving the UI
 * gates the invite button up-front.
 */

import { test, expect, type Page } from '@playwright/test';

const ORG_ID = 'org-team-m5';
const CSRF = 'csrf-team-m5';

interface Member {
  userId: string;
  email: string;
  name: string | null;
  role: string;
  joinedAt: string;
}
interface Invitation {
  id: string;
  email: string;
  role: string;
  expiresAt: string;
  createdAt: string;
  token?: string;
}

interface TeamState {
  members: Member[];
  invitations: Invitation[];
  seatLimit: number;
  /** Records every mutation the doubles accepted, for end-to-end assertions. */
  events: string[];
}

/**
 * Enable the platform capabilities (so the route shell renders the real page,
 * not the local-mode UpgradeCTA) and answer `/user/me` with the authenticated
 * admin + the resolved org context (`orgId`/`orgRole`/`orgSeatLimit`) the team
 * route shell injects into the page.
 */
async function enablePlatform(page: Page, state: TeamState): Promise<void> {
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
      }),
    });
  });
  await page.route('**/api/v1/user/me', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: 'u-admin',
        email: 'admin@team.test',
        name: 'Admin',
        orgId: ORG_ID,
        orgRole: 'admin',
        orgSeatLimit: state.seatLimit > 0 ? state.seatLimit : null,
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

/** Install the stateful team/invitation doubles for the org. */
async function installTeamMock(page: Page, state: TeamState): Promise<void> {
  // GET members / PATCH role / DELETE member.
  await page.route(`**/api/v1/orgs/${ORG_ID}/members/**`, async route => {
    const method = route.request().method();
    const userId = decodeURIComponent(new URL(route.request().url()).pathname.split('/').pop()!);
    if (method === 'PATCH') {
      if (!(await requireCsrf(route))) return;
      const body = JSON.parse(route.request().postData() ?? '{}');
      const member = state.members.find(m => m.userId === userId);
      if (!member) {
        await route.fulfill({ status: 404, contentType: 'application/json', body: '{}' });
        return;
      }
      member.role = body.role;
      state.events.push(`role:${userId}:${body.role}`);
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(member),
      });
      return;
    }
    if (method === 'DELETE') {
      if (!(await requireCsrf(route))) return;
      state.members = state.members.filter(m => m.userId !== userId);
      state.events.push(`remove:${userId}`);
      await route.fulfill({ status: 204, body: '' });
      return;
    }
    await route.fallback();
  });

  await page.route(`**/api/v1/orgs/${ORG_ID}/members`, async route => {
    if (route.request().method() !== 'GET') {
      await route.fallback();
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(state.members),
    });
  });

  // GET list / POST send invitations.
  await page.route(`**/api/v1/orgs/${ORG_ID}/team/invitations`, async route => {
    const method = route.request().method();
    if (method === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(state.invitations),
      });
      return;
    }
    if (method === 'POST') {
      if (!(await requireCsrf(route))) return;
      const body = JSON.parse(route.request().postData() ?? '{}');
      // Mirror the backend's authoritative send-time seat guard.
      if (
        state.seatLimit > 0 &&
        state.members.length + state.invitations.length >= state.seatLimit
      ) {
        await route.fulfill({
          status: 403,
          contentType: 'application/json',
          body: JSON.stringify({ error: 'forbidden', message: 'Seat limit reached for this plan' }),
        });
        return;
      }
      const created: Invitation = {
        id: `inv-${state.invitations.length + 1}`,
        email: body.email,
        role: body.role,
        token: 'raw-accept-token',
        expiresAt: '2026-12-01T00:00:00.000Z',
        createdAt: '2026-06-23T00:00:00.000Z',
      };
      state.invitations.push(created);
      state.events.push(`invite:${body.email}:${body.role}`);
      await route.fulfill({
        status: 201,
        contentType: 'application/json',
        body: JSON.stringify(created),
      });
      return;
    }
    await route.fallback();
  });

  // DELETE revoke invitation (not asserted by the four named tests but kept
  // consistent so the page never hits an unhandled route).
  await page.route(`**/api/v1/orgs/${ORG_ID}/team/invitations/**`, async route => {
    if (route.request().method() !== 'DELETE') {
      await route.fallback();
      return;
    }
    if (!(await requireCsrf(route))) return;
    const id = decodeURIComponent(new URL(route.request().url()).pathname.split('/').pop()!);
    state.invitations = state.invitations.filter(i => i.id !== id);
    state.events.push(`revoke:${id}`);
    await route.fulfill({ status: 204, body: '' });
  });
}

function baseMembers(): Member[] {
  return [
    {
      userId: 'u-admin',
      email: 'admin@team.test',
      name: 'Admin',
      role: 'admin',
      joinedAt: '2026-01-01T00:00:00.000Z',
    },
    {
      userId: 'u-viewer',
      email: 'viewer@team.test',
      name: 'Vic Viewer',
      role: 'viewer',
      joinedAt: '2026-02-01T00:00:00.000Z',
    },
  ];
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

test.describe('M5 Team Management', () => {
  test('e2e_invite_member: admin invites by email and it appears in the pending list', async ({
    page,
  }) => {
    const state: TeamState = {
      members: baseMembers(),
      invitations: [],
      seatLimit: 10,
      events: [],
    };
    await enablePlatform(page, state);
    await installTeamMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/team');
    // The roster loaded → the page is the real TeamPage, not the UpgradeCTA.
    await expect(page.getByText('Vic Viewer')).toBeVisible();

    // Switch to the Invitations tab and open the invite modal.
    await page.getByRole('button', { name: 'Invitations' }).click();
    await expect(page.getByTestId('invitations-table')).toContainText('No pending invitations');
    await page.getByTestId('invite-button').click();

    // Fill the modal (email + role) and send.
    const dialog = page.getByRole('dialog', { name: 'Invite Member' });
    await expect(dialog).toBeVisible();
    await dialog.getByLabel('Email').fill('newhire@team.test');
    await dialog.getByLabel('Role').selectOption('operator');
    await dialog.getByRole('button', { name: 'Send Invitation' }).click();

    // The double recorded the CSRF-authenticated POST...
    await expect.poll(() => state.events).toContain('invite:newhire@team.test:operator');
    // ...and the new invitation is rendered in the pending list.
    await expect(page.getByTestId('invitations-table')).toContainText('newhire@team.test');
    await expect(page.getByRole('dialog', { name: 'Invite Member' })).toBeHidden();
  });

  test('e2e_change_member_role: admin changes a member from viewer to operator', async ({
    page,
  }) => {
    const state: TeamState = {
      members: baseMembers(),
      invitations: [],
      seatLimit: 10,
      events: [],
    };
    await enablePlatform(page, state);
    await installTeamMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/team');
    await expect(page.getByText('Vic Viewer')).toBeVisible();

    // Pick "Operator" in the viewer's role dropdown → opens the confirm dialog.
    await page
      .getByLabel('Change role for viewer@team.test')
      .selectOption('operator');
    const confirm = page.getByRole('dialog', { name: 'Change member role' });
    await expect(confirm).toBeVisible();
    await expect(confirm).toContainText('viewer@team.test');
    await confirm.getByRole('button', { name: 'Change role' }).click();

    // The PATCH fired with CSRF and the roster now shows the new role badge.
    await expect.poll(() => state.events).toContain('role:u-viewer:operator');
    const viewerRow = page.getByTestId('member-row').filter({ hasText: 'viewer@team.test' });
    await expect(viewerRow.getByTestId('member-role-badge')).toHaveText('Operator');
  });

  test('e2e_remove_member: admin removes a member with confirmation', async ({ page }) => {
    const state: TeamState = {
      members: baseMembers(),
      invitations: [],
      seatLimit: 10,
      events: [],
    };
    await enablePlatform(page, state);
    await installTeamMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/team');
    await expect(page.getByText('Vic Viewer')).toBeVisible();

    // Remove the viewer → a confirmation dialog gates the DELETE.
    await page.getByRole('button', { name: 'Remove viewer@team.test' }).click();
    const confirm = page.getByRole('dialog', { name: 'Remove member' });
    await expect(confirm).toBeVisible();
    await expect(confirm).toContainText('viewer@team.test');
    await confirm.getByRole('button', { name: 'Remove' }).click();

    // The DELETE fired with CSRF and the viewer row is gone from the roster,
    // while the admin row remains.
    await expect.poll(() => state.events).toContain('remove:u-viewer');
    await expect(page.getByTestId('member-row')).toHaveCount(1);
    await expect(page.getByText('viewer@team.test')).toBeHidden();
    await expect(page.getByText('admin@team.test')).toBeVisible();
  });

  test('e2e_seat_limit_warning: invite is disabled with a warning at the seat limit', async ({
    page,
  }) => {
    // 2 members + 1 pending invitation == seatLimit 3 → already at the limit.
    const state: TeamState = {
      members: baseMembers(),
      invitations: [
        {
          id: 'inv-pre',
          email: 'pending@team.test',
          role: 'viewer',
          expiresAt: '2026-12-01T00:00:00.000Z',
          createdAt: '2026-06-01T00:00:00.000Z',
        },
      ],
      seatLimit: 3,
      events: [],
    };
    await enablePlatform(page, state);
    await installTeamMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/team');
    await expect(page.getByText('Vic Viewer')).toBeVisible();
    // The seat header reflects the full plan.
    await expect(page.getByTestId('seat-label')).toHaveText('2 / 3 seats');

    await page.getByRole('button', { name: 'Invitations' }).click();
    // The warning shows and the invite button is disabled — no POST can fire.
    await expect(page.getByTestId('seat-limit-warning')).toBeVisible();
    await expect(page.getByTestId('invite-button')).toBeDisabled();
    expect(state.events).not.toContain('invite:');
  });
});
