/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant Usage Page
 *
 * Displays usage analytics and statistics for a specific tenant:
 * - Current usage metrics
 * - Quota utilization
 * - Historical trends (when available)
 */

import { Title } from '@solidjs/meta';
import { useParams, A } from '@solidjs/router';
import { createSignal, onMount, Show } from 'solid-js';
import { UsageChart } from '~/components/admin';
import { adminApiClient } from '~/services/admin/api';
import type { Tenant } from '~/services/admin/types';

export default function TenantUsagePage() {
  const params = useParams<{ id: string }>();
  const [tenant, setTenant] = createSignal<Tenant | null>(null);
  const [loading, setLoading] = createSignal(true);

  onMount(async () => {
    try {
      const data = await adminApiClient.getTenant(params.id);
      setTenant(data);
    } catch (err) {
      console.error('Failed to fetch tenant:', err);
    } finally {
      setLoading(false);
    }
  });

  return (
    <>
      <Title>Usage Analytics - Agent Harbor Admin</Title>

      <div class="space-y-6">
        {/* Breadcrumb */}
        <nav class="flex" aria-label="Breadcrumb">
          <ol class="inline-flex items-center space-x-1 md:space-x-3">
            <li class="inline-flex items-center">
              <A
                href="/admin"
                class="inline-flex items-center text-sm font-medium text-gray-500 hover:text-gray-700"
              >
                Admin
              </A>
            </li>
            <li>
              <div class="flex items-center">
                <svg
                  class="h-5 w-5 text-gray-400"
                  fill="currentColor"
                  viewBox="0 0 20 20"
                  aria-hidden="true"
                >
                  <path
                    fill-rule="evenodd"
                    d="M7.293 14.707a1 1 0 010-1.414L10.586 10 7.293 6.707a1 1 0 011.414-1.414l4 4a1 1 0 010 1.414l-4 4a1 1 0 01-1.414 0z"
                    clip-rule="evenodd"
                  />
                </svg>
                <A
                  href="/admin/tenants"
                  class="ml-1 text-sm font-medium text-gray-500 hover:text-gray-700 md:ml-2"
                >
                  Tenants
                </A>
              </div>
            </li>
            <li>
              <div class="flex items-center">
                <svg
                  class="h-5 w-5 text-gray-400"
                  fill="currentColor"
                  viewBox="0 0 20 20"
                  aria-hidden="true"
                >
                  <path
                    fill-rule="evenodd"
                    d="M7.293 14.707a1 1 0 010-1.414L10.586 10 7.293 6.707a1 1 0 011.414-1.414l4 4a1 1 0 010 1.414l-4 4a1 1 0 01-1.414 0z"
                    clip-rule="evenodd"
                  />
                </svg>
                <A
                  href={`/admin/tenants/${params.id}`}
                  class="ml-1 text-sm font-medium text-gray-500 hover:text-gray-700 md:ml-2"
                >
                  {loading() ? 'Loading...' : (tenant()?.name ?? 'Tenant')}
                </A>
              </div>
            </li>
            <li aria-current="page">
              <div class="flex items-center">
                <svg
                  class="h-5 w-5 text-gray-400"
                  fill="currentColor"
                  viewBox="0 0 20 20"
                  aria-hidden="true"
                >
                  <path
                    fill-rule="evenodd"
                    d="M7.293 14.707a1 1 0 010-1.414L10.586 10 7.293 6.707a1 1 0 011.414-1.414l4 4a1 1 0 010 1.414l-4 4a1 1 0 01-1.414 0z"
                    clip-rule="evenodd"
                  />
                </svg>
                <span class="ml-1 text-sm font-medium text-gray-700 md:ml-2">Usage</span>
              </div>
            </li>
          </ol>
        </nav>

        {/* Navigation Tabs */}
        <Show when={tenant()}>
          <div class="border-b border-gray-200">
            <nav class="-mb-px flex space-x-8" aria-label="Tabs">
              <A
                href={`/admin/tenants/${params.id}`}
                class="whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-gray-500 hover:border-gray-300 hover:text-gray-700"
              >
                Overview
              </A>
              <A
                href={`/admin/tenants/${params.id}/quotas`}
                class="whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-gray-500 hover:border-gray-300 hover:text-gray-700"
              >
                Quotas
              </A>
              <A
                href={`/admin/tenants/${params.id}/api-keys`}
                class="whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-gray-500 hover:border-gray-300 hover:text-gray-700"
              >
                API Keys
              </A>
              <A
                href={`/admin/tenants/${params.id}/usage`}
                class="whitespace-nowrap border-b-2 border-blue-500 px-1 py-4 text-sm font-medium text-blue-600"
              >
                Usage
              </A>
            </nav>
          </div>
        </Show>

        {/* Usage Chart */}
        <UsageChart tenantId={params.id} />
      </div>
    </>
  );
}
