/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Navigation Registry
 *
 * Centralizes all navigation items for the portal and admin layouts.
 * Platform-specific sections are conditionally included based on capabilities.
 * The portal entries are also the source of the home screen's "Portal" menu
 * (`Navbar`), so the sidebar and the home screen cannot disagree about which
 * portal pages exist or which ones the current deployment shows.
 *
 * Item names and section titles are getters that format their message when
 * they are read, so the tables stay module constants while the text follows
 * the current locale.
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { PlatformCapabilities } from '~/contexts/PlatformContext';

/**
 * A single navigation item in the sidebar.
 */
export interface NavItem {
  name: string;
  href: string;
  icon: string;
  exact?: boolean;
  /** If set, this item is only shown when the given capability is true. */
  requires?: keyof PlatformCapabilities;
  /** Show when at least one listed capability is enabled. */
  requiresAny?: (keyof PlatformCapabilities)[];
  /**
   * Only in a hosted deployment (`capabilities.mode === 'hosted'`): the route
   * is guarded by `HostedOnlyRoute` and an open-source server hides the item
   * (Self-Hosted-Fleet M14).
   */
  hostedOnly?: boolean;
}

/**
 * A group of navigation items, optionally with a section title divider.
 */
export interface NavSection {
  /** Section title displayed as a divider. Null for the default/core section. */
  title: string | null;
  items: NavItem[];
  /** If set, the entire section is only shown when the given capability is true. */
  requires?: keyof PlatformCapabilities;
  /** Show when at least one listed capability is enabled. */
  requiresAny?: (keyof PlatformCapabilities)[];
}

// =============================================================================
// Portal navigation
// =============================================================================

const PORTAL_CORE_SECTION: NavSection = {
  title: null,
  items: [
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Dashboard`);
      },
      href: '/portal',
      icon: 'M3 12l2-2m0 0l7-7 7 7M5 10v10a1 1 0 001 1h3m10-11l2 2m-2-2v10a1 1 0 01-1 1h-3m-6 0a1 1 0 001-1v-4a1 1 0 011-1h2a1 1 0 011 1v4a1 1 0 001 1m-6 0h6',
      exact: true,
      hostedOnly: true,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`API Keys`);
      },
      href: '/portal/api-keys',
      icon: 'M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z',
      exact: true,
      hostedOnly: true,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Credentials`);
      },
      href: '/portal/credentials',
      icon: 'M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z',
      exact: true,
    },
    {
      // Account-Limits-Dashboard AL5: every agent account's usage-limit
      // windows and credential expiry. Not a capability-gated feature: the
      // local daemon serves it, and it is distinct from "Usage" below (Agent
      // Harbor's own billing usage).
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Account limits`);
      },
      href: '/portal/account-limits',
      icon: 'M12 8v4l3 3m6-3a9 9 0 11-18 0 9 9 0 0118 0z',
      exact: true,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Usage`);
      },
      href: '/portal/usage',
      icon: 'M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z',
      exact: true,
      hostedOnly: true,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Documentation`);
      },
      href: '/portal/docs',
      icon: 'M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z',
      exact: true,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Support`);
      },
      href: '/portal/support',
      icon: 'M8.228 9c.549-1.165 2.03-2 3.772-2 2.21 0 4 1.343 4 3 0 1.4-1.278 2.575-3.006 2.907-.542.104-.994.54-.994 1.093m0 3h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z',
      exact: true,
      hostedOnly: true,
    },
  ],
};

const PORTAL_ORGANIZATION_SECTION: NavSection = {
  get title() {
    return format(t({ comment: 'Navigation menu section heading' })`Organization`);
  },
  requires: 'teams',
  items: [
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Members`);
      },
      href: '/portal/team',
      icon: 'M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z',
      exact: true,
      requires: 'teams',
    },
    {
      // Org-Team OT7: the first-class team-management page (create/rename/delete
      // teams + member/team-role assignment), gated on the `teams` capability
      // (false in OSS → hidden; the route shows the upgrade stub). The twin of
      // "Org & People" for the `teams` entity — distinct from the M5 "Members"
      // (org_members roster) above.
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Teams`);
      },
      href: '/portal/team-management',
      icon: 'M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z',
      exact: true,
      requires: 'teams',
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Settings`);
      },
      href: '/portal/settings',
      icon: 'M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z',
      exact: true,
      requires: 'teams',
    },
    {
      // Configuration-System Reform CFG5: the org/people/grants editor, gated on
      // the `orgAccess` capability (false in OSS → hidden; the route shows the
      // upgrade stub).
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Org & People`);
      },
      href: '/portal/org-config',
      icon: 'M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z',
      exact: true,
      requires: 'orgAccess',
    },
  ],
};

const PORTAL_BILLING_SECTION: NavSection = {
  get title() {
    return format(t({ comment: 'Navigation menu section heading' })`Billing`);
  },
  requires: 'billing',
  items: [
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Invoices`);
      },
      href: '/portal/billing',
      icon: 'M3 10h18M7 15h1m4 0h1m-7 4h12a3 3 0 003-3V8a3 3 0 00-3-3H6a3 3 0 00-3 3v8a3 3 0 003 3z',
      exact: true,
      requires: 'billing',
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Subscription`);
      },
      href: '/portal/subscription',
      icon: 'M15 5v2m0 4v2m0 4v2M5 5a2 2 0 00-2 2v3a2 2 0 110 4v3a2 2 0 002 2h14a2 2 0 002-2v-3a2 2 0 110-4V7a2 2 0 00-2-2H5z',
      exact: true,
      requires: 'billing',
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Marketplace`);
      },
      href: '/portal/marketplace',
      icon: 'M16 11V7a4 4 0 00-8 0v4M5 9h14l1 12H4L5 9z',
      exact: true,
      requires: 'billing',
    },
  ],
};

const PORTAL_EXECUTORS_SECTION: NavSection = {
  get title() {
    return format(t({ comment: 'Navigation menu section heading' })`Compute`);
  },
  requiresAny: ['byoExecutors', 'managedExecutors'],
  items: [
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Executors`);
      },
      href: '/portal/executors',
      icon: 'M5 12h14M5 12a2 2 0 01-2-2V6a2 2 0 012-2h14a2 2 0 012 2v4a2 2 0 01-2 2M5 12a2 2 0 00-2 2v4a2 2 0 002 2h14a2 2 0 00-2-2m-2-4h.01M17 16h.01',
      exact: true,
    },
  ],
};

/**
 * The portal navigation, in sidebar order: the one list both the portal's
 * side navigation and the home screen's portal menu are built from.
 */
const PORTAL_SECTIONS: readonly NavSection[] = [
  PORTAL_CORE_SECTION,
  PORTAL_ORGANIZATION_SECTION,
  PORTAL_EXECUTORS_SECTION,
  PORTAL_BILLING_SECTION,
];

/**
 * Returns the portal navigation sections, filtering based on capabilities.
 */
export function getPortalNavSections(capabilities: PlatformCapabilities): NavSection[] {
  return filterSections(PORTAL_SECTIONS, capabilities);
}

/**
 * Every portal navigation item, ungated, in sidebar order. This is the
 * registry's whole list of portal pages; the completeness test compares it
 * with the files under `routes/portal/` (Account-Limits-Dashboard AL47), so a
 * portal route without an entry here, or an entry without a route, fails.
 */
export function getAllPortalNavItems(): NavItem[] {
  return PORTAL_SECTIONS.flatMap(section => section.items);
}

/**
 * Portal pages deliberately left out of the home screen's portal menu,
 * by `href`. Empty: every portal page is reachable from home
 * (specs/WebUI-PRD.md § "Portal navigation from the home screen"). An entry
 * here needs a reason recorded in that section; the completeness test fails
 * on an entry that names no portal page.
 */
export const HOME_PORTAL_EXCLUDED_HREFS: readonly string[] = [];

/**
 * The portal pages the tasks view's top bar (the app's home screen) offers in
 * its "Portal" menu: the portal sidebar's own sections, filtered by the same
 * capabilities, minus {@link HOME_PORTAL_EXCLUDED_HREFS}. Derived, never
 * listed, so a page added to the portal navigation reaches the home screen
 * with no further change, and a page the sidebar hides (hosted-only outside a
 * hosted deployment, or a missing capability) is hidden here too.
 */
export function getHomePortalNavSections(capabilities: PlatformCapabilities): NavSection[] {
  return getPortalNavSections(capabilities)
    .map(section => ({
      ...section,
      items: section.items.filter(item => !HOME_PORTAL_EXCLUDED_HREFS.includes(item.href)),
    }))
    .filter(section => section.items.length > 0);
}

/** {@link getHomePortalNavSections} flattened, in menu order. */
export function getHomePortalNavItems(capabilities: PlatformCapabilities): NavItem[] {
  return getHomePortalNavSections(capabilities).flatMap(section => section.items);
}

/**
 * Portal pages the top bar also links directly, beside the "Portal" menu, in
 * this order. AL46 put "Account limits" there; it stays a one-click link.
 */
const HOME_PINNED_PORTAL_HREFS: readonly string[] = ['/portal/account-limits'];

/**
 * The pinned top-bar links: the home menu's own items for
 * {@link HOME_PINNED_PORTAL_HREFS}, so a pinned page is gated exactly as the
 * menu and the sidebar gate it.
 */
export function getHomePinnedPortalNavItems(capabilities: PlatformCapabilities): NavItem[] {
  const items = getHomePortalNavItems(capabilities);
  return HOME_PINNED_PORTAL_HREFS.flatMap(href => items.filter(item => item.href === href));
}

// =============================================================================
// App menu (the hamburger menu of the top bar)
// =============================================================================

/**
 * The destinations of the app itself, before the portal's. Each is a page the
 * top bar used to link directly; they now live in the hamburger menu
 * (specs/WebUI-Task-Details-Page.md, TDP-AREQ8). The Dashboard is
 * `/dashboard` (WHOME-AREQ1: `/` is the new-conversation page).
 */
const APP_MENU_CORE_SECTION: NavSection = {
  title: null,
  items: [
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Dashboard`);
      },
      href: '/dashboard',
      icon: 'M3 12l2-2m0 0l7-7 7 7M5 10v10a1 1 0 001 1h3m10-11l2 2m-2-2v10a1 1 0 01-1 1h-3m-6 0a1 1 0 001-1v-4a1 1 0 011-1h2a1 1 0 011 1v4a1 1 0 001 1m-6 0h6',
      exact: true,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Analytics`);
      },
      href: '/analytics',
      icon: 'M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z',
      exact: true,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Org & Heartbeat`);
      },
      href: '/org-chart',
      icon: 'M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z',
      exact: true,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Settings`);
      },
      href: '/settings',
      icon: 'M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z M15 12a3 3 0 11-6 0 3 3 0 016 0z',
      exact: true,
    },
    {
      // The call history (WebUI-PRD.md WCALL-AREQ7).
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Calls`);
      },
      href: '/calls',
      icon: 'M3 5a2 2 0 012-2h3.28a1 1 0 01.948.684l1.498 4.493a1 1 0 01-.502 1.21l-2.257 1.13a11.042 11.042 0 005.516 5.517l1.13-2.257a1 1 0 011.21-.502l4.493 1.498a1 1 0 01.684.949V19a2 2 0 01-2 2h-1C9.716 21 3 14.284 3 6V5z',
      exact: false,
    },
  ],
};

/**
 * Every navigation destination, for the hamburger menu: the app's own pages,
 * then the portal pages {@link getHomePortalNavSections} derives from the
 * portal sidebar (so a page added there reaches the menu with no edit here,
 * and a page the deployment hides stays hidden). The portal's untitled core
 * section is titled "Portal" so the menu says where those pages are.
 */
/**
 * The menu entry that ends a single-user hub session (`/auth/sign-out`,
 * WSIGN-AREQ3). Shown only to a browser signed in to a hub that requires
 * sign-in: elsewhere there is no session to end.
 */
const SIGN_OUT_SECTION: NavSection = {
  title: null,
  items: [
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Sign out`);
      },
      href: '/auth/sign-out',
      icon: 'M17 16l4-4m0 0l-4-4m4 4H7m6 4v1a3 3 0 01-3 3H6a3 3 0 01-3-3V7a3 3 0 013-3h4a3 3 0 013 3v1',
      exact: true,
    },
  ],
};

export function getAppMenuSections(
  capabilities: PlatformCapabilities,
  options: { signedInToHub?: boolean } = {},
): NavSection[] {
  const portal = getHomePortalNavSections(capabilities).map(section => ({
    ...section,
    title: section.title ?? format(t({ comment: 'Navigation menu section heading' })`Portal`),
  }));
  const sections = [APP_MENU_CORE_SECTION, ...portal];
  return options.signedInToHub ? [...sections, SIGN_OUT_SECTION] : sections;
}

// =============================================================================
// Admin navigation
// =============================================================================

const ADMIN_CORE_SECTION: NavSection = {
  title: null,
  items: [
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Dashboard`);
      },
      href: '/admin',
      icon: 'M3 12l2-2m0 0l7-7 7 7M5 10v10a1 1 0 001 1h3m10-11l2 2m-2-2v10a1 1 0 01-1 1h-3m-6 0a1 1 0 001-1v-4a1 1 0 011-1h2a1 1 0 011 1v4a1 1 0 001 1m-6 0h6',
      exact: true,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Tenants`);
      },
      href: '/admin/tenants',
      icon: 'M19 21V5a2 2 0 00-2-2H7a2 2 0 00-2 2v16m14 0h2m-2 0h-5m-9 0H3m2 0h5M9 7h1m-1 4h1m4-4h1m-1 4h1m-5 10v-5a1 1 0 011-1h2a1 1 0 011 1v5m-4 0h4',
      exact: false,
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Audit Logs`);
      },
      href: '/admin/audit',
      icon: 'M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z',
      exact: true,
    },
  ],
};

const ADMIN_PLATFORM_SECTION: NavSection = {
  get title() {
    return format(t({ comment: 'Navigation menu section heading' })`Platform`);
  },
  requires: 'billing',
  items: [
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Customers`);
      },
      href: '/admin/customers',
      icon: 'M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z',
      exact: false,
      requires: 'billing',
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Revenue`);
      },
      href: '/admin/revenue',
      icon: 'M12 8c-1.657 0-3 .895-3 2s1.343 2 3 2 3 .895 3 2-1.343 2-3 2m0-8c1.11 0 2.08.402 2.599 1M12 8V7m0 1v8m0 0v1m0-1c-1.11 0-2.08-.402-2.599-1M21 12a9 9 0 11-18 0 9 9 0 0118 0z',
      exact: true,
      requires: 'billing',
    },
    {
      get name() {
        return format(t({ comment: 'Navigation menu entry' })`Executors`);
      },
      href: '/admin/executors',
      icon: 'M5 12h14M5 12a2 2 0 01-2-2V6a2 2 0 012-2h14a2 2 0 012 2v4a2 2 0 01-2 2M5 12a2 2 0 00-2 2v4a2 2 0 002 2h14a2 2 0 002-2v-4a2 2 0 00-2-2m-2-4h.01M17 16h.01',
      exact: true,
      requires: 'managedExecutors',
    },
  ],
};

/**
 * Returns the admin navigation sections, filtering based on capabilities.
 */
export function getAdminNavSections(capabilities: PlatformCapabilities): NavSection[] {
  return filterSections([ADMIN_CORE_SECTION, ADMIN_PLATFORM_SECTION], capabilities);
}

// =============================================================================
// Helpers
// =============================================================================

/**
 * Filters sections and their items based on platform capabilities.
 * - Removes entire sections whose `requires` capability is not met.
 * - Removes individual items whose `requires` capability is not met.
 * - Removes sections that end up with zero items after filtering.
 */
function filterSections(
  sections: readonly NavSection[],
  capabilities: PlatformCapabilities,
): NavSection[] {
  return sections
    .filter(
      section =>
        (!section.requires || capabilities[section.requires] === true) &&
        (!section.requiresAny ||
          section.requiresAny.some(capability => capabilities[capability] === true)),
    )
    .map(section => ({
      ...section,
      items: section.items.filter(
        item =>
          (!item.hostedOnly || capabilities.mode === 'hosted') &&
          (!item.requires || capabilities[item.requires] === true) &&
          (!item.requiresAny ||
            item.requiresAny.some(capability => capabilities[capability] === true)),
      ),
    }))
    .filter(section => section.items.length > 0);
}
