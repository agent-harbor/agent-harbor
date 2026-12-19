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

import { format, t, verbatim } from '@agent-harbor/webui-shared/l10n';

import { ApiKeyManager, QuotaEditor, UsageChart } from '../../components/admin';
import { AdminBreadcrumb } from './AdminBreadcrumb';
import type { TenantSectionPageVM } from './tenant-section-page-vm';

export function TenantSectionPageView(props: { vm: TenantSectionPageVM }): JSX.Element {
  const vm = () => props.vm;
  return (
    <div class="space-y-6">
      <AdminBreadcrumb
        items={[
          { label: t`Tenants`, href: '/admin/tenants' },
          // Already formatted by the viewmodel (or the tenant's own name).
          { label: verbatim(vm().tenantName()), href: `/admin/tenants/${vm().tenantId()}` },
          { label: verbatim(vm().sectionLabel) },
        ]}
      />

      <div class="border-b border-bdr">
        <nav class="-mb-px flex space-x-8" aria-label={format(t`Tabs`)}>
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
