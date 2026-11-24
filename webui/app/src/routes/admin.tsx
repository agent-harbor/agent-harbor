/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Admin Dashboard Layout
 *
 * This is the root layout for all admin routes. It provides:
 * - Admin-specific navigation sidebar
 * - Breadcrumb navigation
 * - Consistent styling across admin pages
 *
 * All routes under /admin/* are rendered within this layout.
 */

import { RouteSectionProps, A, useLocation } from '@solidjs/router';
import { Title, Meta } from '@solidjs/meta';
import { For } from 'solid-js';

import { HostedAuthGate } from '~/components/platform/HostedAuthGate';
import { HostedOnlyRoute } from '~/components/platform/HostedOnlyRoute';
import { usePlatform } from '~/contexts/PlatformContext';
import { getAdminNavSections, type NavItem } from '~/lib/nav-registry';

export default function AdminLayout(props: RouteSectionProps) {
  const location = useLocation();
  const { capabilities } = usePlatform();

  const sections = () => getAdminNavSections(capabilities());

  /**
   * Check if a nav item is currently active.
   */
  const isActive = (item: NavItem) => {
    if (item.exact) {
      return location.pathname === item.href;
    }
    return location.pathname.startsWith(item.href);
  };

  return (
    <>
      <Title>Agent Harbor Admin</Title>
      <Meta
        name="description"
        content="Admin dashboard for managing Agent Harbor multi-tenant deployment"
      />

      {/* Self-Hosted-Fleet M14: the admin plane exists only in a hosted
          deployment; an open-source server says so instead of rendering
          pages whose endpoints it does not serve. */}
      <HostedOnlyRoute areaLabel="The admin dashboard">
        <HostedAuthGate requireAdmin>
          <div class="flex h-screen bg-surface-page">
            {/* Sidebar */}
            <aside class="relative hidden w-64 flex-shrink-0 border-r border-bdr bg-surface-card md:block">
              {/* Logo/Header */}
              <div class="window-titlebar flex h-16 items-center border-b border-bdr px-6 window-inset:pl-[var(--window-controls-inset-start)]">
                <A href="/" class="flex items-center">
                  <svg
                    class="h-8 w-8 text-brand"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M19.428 15.428a2 2 0 00-1.022-.547l-2.387-.477a6 6 0 00-3.86.517l-.318.158a6 6 0 01-3.86.517L6.05 15.21a2 2 0 00-1.806.547M8 4h8l-1 1v5.172a2 2 0 00.586 1.414l5 5c1.26 1.26.367 3.414-1.415 3.414H4.828c-1.782 0-2.674-2.154-1.414-3.414l5-5A2 2 0 009 10.172V5L8 4z"
                    />
                  </svg>
                  <span class="ml-2 text-lg font-mono font-bold text-heading">Admin</span>
                </A>
              </div>

              {/* Navigation */}
              <nav class="mt-6 px-3">
                <For each={sections()}>
                  {section => (
                    <div class={section.title ? 'mt-6' : ''}>
                      {section.title && (
                        <h3 class="mb-2 px-3 text-xs font-semibold uppercase tracking-wider text-muted">
                          {section.title}
                        </h3>
                      )}
                      <ul class="space-y-1">
                        <For each={section.items}>
                          {item => (
                            <li>
                              <A
                                href={item.href}
                                class={`group flex items-center rounded-md px-3 py-2 text-sm font-medium ${
                                  isActive(item)
                                    ? 'bg-brand-light text-brand font-semibold border-l-2 border-brand'
                                    : 'text-secondary hover:bg-surface-hover hover:text-heading'
                                }`}
                              >
                                <svg
                                  class={`mr-3 h-5 w-5 ${
                                    isActive(item)
                                      ? 'text-brand'
                                      : 'text-muted group-hover:text-secondary'
                                  }`}
                                  fill="none"
                                  stroke="currentColor"
                                  viewBox="0 0 24 24"
                                >
                                  <path
                                    stroke-linecap="round"
                                    stroke-linejoin="round"
                                    stroke-width="2"
                                    d={item.icon}
                                  />
                                </svg>
                                {item.name}
                              </A>
                            </li>
                          )}
                        </For>
                      </ul>
                    </div>
                  )}
                </For>
              </nav>

              {/* Back to main app.
                Pinned to the bottom of the SIDEBAR, which is why the `aside`
                carries `relative`: without a positioned ancestor this
                `absolute inset-x-0 bottom-0` bar resolves against the initial
                containing block, spanning the whole viewport width and
                silently swallowing clicks on anything in the bottom strip of
                every admin/portal page (the quota form's Reset / Save Quotas
                buttons, for instance). */}
              <div class="absolute bottom-0 left-0 right-0 border-t border-bdr p-4">
                <A href="/" class="flex items-center text-sm text-muted hover:text-brand">
                  <svg class="mr-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M10 19l-7-7m0 0l7-7m-7 7h18"
                    />
                  </svg>
                  Back to Agent Harbor
                </A>
              </div>
            </aside>

            {/* Main Content */}
            <div class="flex flex-1 flex-col overflow-hidden">
              {/* Top Header (Mobile) */}
              <header class="window-titlebar flex h-16 items-center justify-between border-b border-bdr bg-surface-overlay px-4 md:hidden window-inset:pl-[var(--window-controls-inset-start)]">
                <A href="/" class="flex items-center">
                  <svg
                    class="h-8 w-8 text-brand"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M19.428 15.428a2 2 0 00-1.022-.547l-2.387-.477a6 6 0 00-3.86.517l-.318.158a6 6 0 01-3.86.517L6.05 15.21a2 2 0 00-1.806.547M8 4h8l-1 1v5.172a2 2 0 00.586 1.414l5 5c1.26 1.26.367 3.414-1.415 3.414H4.828c-1.782 0-2.674-2.154-1.414-3.414l5-5A2 2 0 009 10.172V5L8 4z"
                    />
                  </svg>
                  <span class="ml-2 text-lg font-semibold text-heading">Admin</span>
                </A>

                {/* Mobile menu button - would need state management for dropdown */}
                <button class="rounded-md p-2 text-secondary hover:bg-surface-hover hover:text-primary">
                  <span class="sr-only">Open menu</span>
                  <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M4 6h16M4 12h16M4 18h16"
                    />
                  </svg>
                </button>
              </header>

              {/* Page Content */}
              <main class="flex-1 overflow-y-auto p-6" id="admin-main">
                {props.children}
              </main>
            </div>
          </div>
        </HostedAuthGate>
      </HostedOnlyRoute>
    </>
  );
}
