/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-ins for the admin and portal route layouts (routes/admin.tsx,
 * routes/portal.tsx) for the page stories: the same sidebar, with plain links
 * instead of the router's <A>. Their brand row carries the window-controls
 * safe area as the routes' does (WUI-SH-9).
 */

import type { JSX } from 'solid-js';

import { StorybookProviders } from './MockProviders';

/**
 * Admin layout using real sidebar structure.
 * Mirrors the structure of routes/admin.tsx.
 */
export const AdminPageLayout = (props: { children: JSX.Element; activeNav?: string }) => {
  const navItems = [
    { name: 'Dashboard', href: '/admin' },
    { name: 'Tenants', href: '/admin/tenants' },
    { name: 'Audit Logs', href: '/admin/audit' },
    { name: 'Settings', href: '/admin/settings' },
  ];

  return (
    <StorybookProviders>
      <div class="flex h-screen bg-surface-page">
        <aside class="hidden w-64 flex-shrink-0 border-r border-bdr bg-surface-card md:block">
          <div class="window-titlebar flex h-16 items-center border-b border-bdr px-6 window-inset:pl-[var(--window-controls-inset-start)]">
            <span class="text-lg font-semibold text-heading">Admin</span>
          </div>
          <nav class="mt-6 px-3">
            <ul class="space-y-1">
              {navItems.map(item => (
                <li>
                  <a
                    href={item.href}
                    class={`group flex items-center rounded-md px-3 py-2 text-sm font-medium ${
                      item.name === (props.activeNav ?? 'Dashboard')
                        ? 'border-l-2 border-brand bg-brand-light font-semibold text-brand'
                        : 'text-secondary hover:bg-surface-hover hover:text-heading'
                    }`}
                  >
                    {item.name}
                  </a>
                </li>
              ))}
            </ul>
          </nav>
        </aside>
        <div class="flex flex-1 flex-col overflow-hidden">
          <main class="flex-1 overflow-y-auto p-6">{props.children}</main>
        </div>
      </div>
    </StorybookProviders>
  );
};

/**
 * Portal layout using real sidebar structure.
 * Mirrors the structure of routes/portal.tsx.
 */
export const PortalPageLayout = (props: { children: JSX.Element; activeNav?: string }) => {
  const navItems = [
    { name: 'Dashboard', href: '/portal' },
    { name: 'API Keys', href: '/portal/api-keys' },
    { name: 'Usage', href: '/portal/usage' },
    { name: 'Documentation', href: '/portal/docs' },
    { name: 'Support', href: '/portal/support' },
    { name: 'Billing', href: '/portal/billing' },
  ];

  return (
    <StorybookProviders>
      <div class="flex h-screen bg-surface-page">
        <aside class="hidden w-64 flex-shrink-0 border-r border-bdr bg-surface-card md:block">
          <div class="window-titlebar flex h-16 items-center border-b border-bdr px-6 window-inset:pl-[var(--window-controls-inset-start)]">
            <span class="text-lg font-semibold text-heading">Portal</span>
          </div>
          <nav class="mt-6 px-3">
            <ul class="space-y-1">
              {navItems.map(item => (
                <li>
                  <a
                    href={item.href}
                    class={`group flex items-center rounded-md px-3 py-2 text-sm font-medium ${
                      item.name === (props.activeNav ?? 'Dashboard')
                        ? 'border-l-2 border-brand bg-brand-light font-semibold text-brand'
                        : 'text-secondary hover:bg-surface-hover hover:text-heading'
                    }`}
                  >
                    {item.name}
                  </a>
                </li>
              ))}
            </ul>
          </nav>
        </aside>
        <div class="flex flex-1 flex-col overflow-hidden">
          <main class="flex-1 overflow-y-auto p-6">{props.children}</main>
        </div>
      </div>
    </StorybookProviders>
  );
};
