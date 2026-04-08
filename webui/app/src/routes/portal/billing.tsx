/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal Billing Page
 *
 * Placeholder page for billing and invoice history.
 * Displays a "Coming Soon" message as this feature is not yet implemented.
 */

import { Title } from '@solidjs/meta';
import { A } from '@solidjs/router';

export default function PortalBillingPage() {
  return (
    <>
      <Title>Billing - Agent Harbor Portal</Title>

      <div class="space-y-6">
        {/* Header */}
        <div>
          <h1 class="text-2xl font-bold text-white">Billing</h1>
          <p class="mt-1 text-sm text-gray-400">
            View your invoices and manage billing information.
          </p>
        </div>

        {/* Coming Soon Card */}
        <div class="rounded-xl border border-gray-800/60 bg-gray-900 p-8 shadow-sm hover:shadow-[0_0_15px_rgba(0,255,247,0.06)] transition-all duration-200">
          <div class="flex flex-col items-center justify-center py-12 text-center">
            {/* Icon */}
            <div class="flex h-20 w-20 items-center justify-center rounded-full bg-brand/20">
              <svg
                class="h-10 w-10 text-brand"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M3 10h18M7 15h1m4 0h1m-7 4h12a3 3 0 003-3V8a3 3 0 00-3-3H6a3 3 0 00-3 3v8a3 3 0 003 3z"
                />
              </svg>
            </div>

            {/* Title */}
            <h2 class="mt-6 text-xl font-semibold text-white">Coming Soon</h2>

            {/* Description */}
            <p class="mt-2 max-w-md text-gray-400">
              We're working on a self-service billing portal where you'll be able to view invoices,
              update payment methods, and manage your subscription.
            </p>

            {/* Features List */}
            <div class="mt-8 text-left">
              <h3 class="text-sm font-medium text-gray-300">Planned Features:</h3>
              <ul class="mt-3 space-y-2 text-sm text-gray-400">
                <li class="flex items-center">
                  <svg
                    class="mr-2 h-4 w-4 text-brand"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M5 13l4 4L19 7"
                    />
                  </svg>
                  Invoice history and downloads
                </li>
                <li class="flex items-center">
                  <svg
                    class="mr-2 h-4 w-4 text-brand"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M5 13l4 4L19 7"
                    />
                  </svg>
                  Payment method management
                </li>
                <li class="flex items-center">
                  <svg
                    class="mr-2 h-4 w-4 text-brand"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M5 13l4 4L19 7"
                    />
                  </svg>
                  Subscription tier upgrades
                </li>
                <li class="flex items-center">
                  <svg
                    class="mr-2 h-4 w-4 text-brand"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M5 13l4 4L19 7"
                    />
                  </svg>
                  Usage-based billing details
                </li>
              </ul>
            </div>

            {/* Contact Link */}
            <div class="mt-8">
              <p class="text-sm text-gray-400">
                For billing inquiries, please{' '}
                <A href="/portal/support" class="text-brand hover:underline">
                  contact support
                </A>
                .
              </p>
            </div>
          </div>
        </div>

        {/* Current Plan Placeholder */}
        <div class="rounded-xl border border-gray-800/60 bg-gray-900 p-6 shadow-sm hover:shadow-[0_0_15px_rgba(0,255,247,0.06)] transition-all duration-200">
          <h3 class="text-sm font-medium text-white">Current Plan</h3>
          <div class="mt-4 flex items-center justify-between">
            <div>
              <p class="text-lg font-semibold text-white">Standard Plan</p>
              <p class="text-sm text-gray-400">Includes all core features</p>
            </div>
            <span class="rounded-full bg-brand/20 px-3 py-1 text-sm font-medium text-brand">
              Active
            </span>
          </div>
          <div class="mt-4 text-sm text-gray-400">
            Contact support to inquire about plan upgrades or custom enterprise pricing.
          </div>
        </div>
      </div>
    </>
  );
}
