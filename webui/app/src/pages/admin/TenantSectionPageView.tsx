/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A tenant's section page (`/admin/tenants/<id>/quotas`, `/api-keys`,
 * `/usage`): the breadcrumb (Admin, Tenants, the tenant, the section), the
 * tenant's tabs and the section's editor (QuotaEditor, ApiKeyManager,
 * UsageChart), rendered from its page ViewModel. The editors read the admin
 * API through `AdminApiProvider`.
 */

import { A } from '@solidjs/router';
import { For, Match, Switch, type JSX } from 'solid-js';

import { ApiKeyManager, QuotaEditor, UsageChart } from '../../components/admin';
import type { TenantSectionPageVM } from './tenant-section-page-vm';

function Chevron(): JSX.Element {
  return (
    <svg class="h-5 w-5 text-secondary" fill="currentColor" viewBox="0 0 20 20" aria-hidden="true">
      <path
        fill-rule="evenodd"
        d="M7.293 14.707a1 1 0 010-1.414L10.586 10 7.293 6.707a1 1 0 011.414-1.414l4 4a1 1 0 010 1.414l-4 4a1 1 0 01-1.414 0z"
        clip-rule="evenodd"
      />
    </svg>
  );
}

const crumbLink = 'ml-1 text-sm font-medium text-secondary hover:text-primary md:ml-2';

export function TenantSectionPageView(props: { vm: TenantSectionPageVM }): JSX.Element {
  const vm = () => props.vm;
  return (
    <div class="space-y-6">
      <nav class="flex" aria-label="Breadcrumb">
        <ol class="inline-flex items-center space-x-1 md:space-x-3">
          <li class="inline-flex items-center">
            <A
              href="/admin"
              class="inline-flex items-center text-sm font-medium text-secondary hover:text-primary"
            >
              Admin
            </A>
          </li>
          <li>
            <div class="flex items-center">
              <Chevron />
              <A href="/admin/tenants" class={crumbLink}>
                Tenants
              </A>
            </div>
          </li>
          <li>
            <div class="flex items-center">
              <Chevron />
              <A href={`/admin/tenants/${vm().tenantId()}`} class={crumbLink}>
                {vm().tenantName()}
              </A>
            </div>
          </li>
          <li aria-current="page">
            <div class="flex items-center">
              <Chevron />
              <span class="ml-1 text-sm font-medium text-primary md:ml-2">{vm().sectionLabel}</span>
            </div>
          </li>
        </ol>
      </nav>

      <div class="border-b border-bdr">
        <nav class="-mb-px flex space-x-8" aria-label="Tabs">
          <For each={vm().tabs()}>
            {tab => (
              <A
                href={tab.href}
                class={
                  tab.active
                    ? 'whitespace-nowrap border-b-2 border-brand px-1 py-4 text-sm font-medium text-brand'
                    : 'whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-secondary hover:border-bdr hover:text-primary'
                }
                {...(tab.active ? { 'aria-current': 'page' as const } : {})}
              >
                {tab.label}
              </A>
            )}
          </For>
        </nav>
      </div>

      <Switch>
        <Match when={vm().section === 'quotas'}>
          <QuotaEditor tenantId={vm().tenantId()} />
        </Match>
        <Match when={vm().section === 'api-keys'}>
          <ApiKeyManager tenantId={vm().tenantId()} />
        </Match>
        <Match when={vm().section === 'usage'}>
          <UsageChart tenantId={vm().tenantId()} />
        </Match>
      </Switch>
    </div>
  );
}
