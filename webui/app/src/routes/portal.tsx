/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant Self-Service Portal Layout
 *
 * This is the root layout for all portal routes. It provides:
 * - Portal-specific navigation sidebar (teal color scheme to distinguish from admin)
 * - Tenant-scoped navigation
 * - Consistent styling across portal pages
 *
 * All routes under /portal/* are rendered within this layout.
 * Unlike the admin dashboard, portal users can only see their own tenant's data.
 */

import { RouteSectionProps, A, useLocation } from '@solidjs/router';
import { Title, Meta } from '@solidjs/meta';

/**
 * Navigation items for the portal sidebar.
 */
const NAV_ITEMS = [
  {
    name: 'Dashboard',
    href: '/portal',
    icon: 'M3 12l2-2m0 0l7-7 7 7M5 10v10a1 1 0 001 1h3m10-11l2 2m-2-2v10a1 1 0 01-1 1h-3m-6 0a1 1 0 001-1v-4a1 1 0 011-1h2a1 1 0 011 1v4a1 1 0 001 1m-6 0h6',
    exact: true,
  },
  {
    name: 'API Keys',
    href: '/portal/api-keys',
    icon: 'M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z',
    exact: true,
  },
  {
    name: 'Usage',
    href: '/portal/usage',
    icon: 'M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z',
    exact: true,
  },
  {
    name: 'Documentation',
    href: '/portal/docs',
    icon: 'M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z',
    exact: true,
  },
  {
    name: 'Support',
    href: '/portal/support',
    icon: 'M8.228 9c.549-1.165 2.03-2 3.772-2 2.21 0 4 1.343 4 3 0 1.4-1.278 2.575-3.006 2.907-.542.104-.994.54-.994 1.093m0 3h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z',
    exact: true,
  },
  {
    name: 'Billing',
    href: '/portal/billing',
    icon: 'M3 10h18M7 15h1m4 0h1m-7 4h12a3 3 0 003-3V8a3 3 0 00-3-3H6a3 3 0 00-3 3v8a3 3 0 003 3z',
    exact: true,
  },
];

export default function PortalLayout(props: RouteSectionProps) {
  const location = useLocation();

  /**
   * Check if a nav item is currently active.
   */
  const isActive = (item: (typeof NAV_ITEMS)[0]) => {
    if (item.exact) {
      return location.pathname === item.href;
    }
    return location.pathname.startsWith(item.href);
  };

  return (
    <>
      <Title>Agent Harbor Portal</Title>
      <Meta name="description" content="Tenant self-service portal for Agent Harbor" />

      <div class="flex h-screen bg-gray-100">
        {/* Sidebar - using teal color scheme to distinguish from admin (blue) */}
        <aside class="hidden w-64 flex-shrink-0 border-r border-gray-200 bg-white md:block">
          {/* Logo/Header */}
          <div class="flex h-16 items-center border-b border-gray-200 px-6">
            <A href="/portal" class="flex items-center">
              <svg
                class="h-8 w-8 text-teal-600"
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
              <span class="ml-2 text-lg font-semibold text-gray-900">Portal</span>
            </A>
          </div>

          {/* Navigation */}
          <nav class="mt-6 px-3">
            <ul class="space-y-1">
              {NAV_ITEMS.map(item => (
                <li>
                  <A
                    href={item.href}
                    class={`group flex items-center rounded-lg px-3 py-2 text-sm font-medium ${
                      isActive(item)
                        ? 'bg-teal-50 text-teal-700'
                        : 'text-gray-700 hover:bg-gray-50 hover:text-gray-900'
                    }`}
                  >
                    <svg
                      class={`mr-3 h-5 w-5 ${
                        isActive(item)
                          ? 'text-teal-500'
                          : 'text-gray-400 group-hover:text-gray-500'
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
              ))}
            </ul>
          </nav>

          {/* Back to main app */}
          <div class="absolute bottom-0 left-0 right-0 border-t border-gray-200 p-4">
            <A href="/" class="flex items-center text-sm text-gray-500 hover:text-gray-700">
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
          <header class="flex h-16 items-center justify-between border-b border-gray-200 bg-white px-4 md:hidden">
            <A href="/portal" class="flex items-center">
              <svg
                class="h-8 w-8 text-teal-600"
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
              <span class="ml-2 text-lg font-semibold text-gray-900">Portal</span>
            </A>

            {/* Mobile menu button */}
            <button class="rounded-md p-2 text-gray-400 hover:bg-gray-100 hover:text-gray-500">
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
          <main class="flex-1 overflow-y-auto p-6" id="portal-main">
            {props.children}
          </main>
        </div>
      </div>
    </>
  );
}
