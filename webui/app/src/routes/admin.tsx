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
import { createMemo, Show } from 'solid-js';

/**
 * Navigation items for the admin sidebar.
 */
const NAV_ITEMS = [
  {
    name: 'Dashboard',
    href: '/admin',
    icon: 'M3 12l2-2m0 0l7-7 7 7M5 10v10a1 1 0 001 1h3m10-11l2 2m-2-2v10a1 1 0 01-1 1h-3m-6 0a1 1 0 001-1v-4a1 1 0 011-1h2a1 1 0 011 1v4a1 1 0 001 1m-6 0h6',
    exact: true,
  },
  {
    name: 'Tenants',
    href: '/admin/tenants',
    icon: 'M19 21V5a2 2 0 00-2-2H7a2 2 0 00-2 2v16m14 0h2m-2 0h-5m-9 0H3m2 0h5M9 7h1m-1 4h1m4-4h1m-1 4h1m-5 10v-5a1 1 0 011-1h2a1 1 0 011 1v5m-4 0h4',
    exact: false,
  },
  {
    name: 'Audit Logs',
    href: '/admin/audit',
    icon: 'M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z',
    exact: true,
  },
  {
    name: 'Settings',
    href: '/admin/settings',
    icon: 'M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z',
    exact: true,
  },
];

export default function AdminLayout(props: RouteSectionProps) {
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
      <Title>Agent Harbor Admin</Title>
      <Meta
        name="description"
        content="Admin dashboard for managing Agent Harbor multi-tenant deployment"
      />

      <div class="flex h-screen bg-gray-100">
        {/* Sidebar */}
        <aside class="hidden w-64 flex-shrink-0 border-r border-gray-200 bg-white md:block">
          {/* Logo/Header */}
          <div class="flex h-16 items-center border-b border-gray-200 px-6">
            <A href="/" class="flex items-center">
              <svg
                class="h-8 w-8 text-blue-600"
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
              <span class="ml-2 text-lg font-semibold text-gray-900">Admin</span>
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
                        ? 'bg-blue-50 text-blue-700'
                        : 'text-gray-700 hover:bg-gray-50 hover:text-gray-900'
                    }`}
                  >
                    <svg
                      class={`mr-3 h-5 w-5 ${
                        isActive(item)
                          ? 'text-blue-500'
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
            <A
              href="/"
              class="flex items-center text-sm text-gray-500 hover:text-gray-700"
            >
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
            <A href="/" class="flex items-center">
              <svg
                class="h-8 w-8 text-blue-600"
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
              <span class="ml-2 text-lg font-semibold text-gray-900">Admin</span>
            </A>

            {/* Mobile menu button - would need state management for dropdown */}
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
          <main class="flex-1 overflow-y-auto p-6" id="admin-main">
            {props.children}
          </main>
        </div>
      </div>
    </>
  );
}
