/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The create-tenant page (`/admin/tenants/new`): the organization's name and
 * URL slug, rendered from its page ViewModel.
 */

import { A } from '@solidjs/router';
import { Show, type JSX } from 'solid-js';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { AdminBreadcrumb } from './AdminBreadcrumb';
import type { CreateTenantPageVM } from './create-tenant-page-vm';

export function CreateTenantPageView(props: { vm: CreateTenantPageVM }): JSX.Element {
  const vm = () => props.vm;
  return (
    <div class="space-y-6">
      <AdminBreadcrumb
        items={[{ label: t`Tenants`, href: '/admin/tenants' }, { label: t`New Tenant` }]}
      />

      <div>
        <h2 class="text-xl font-semibold text-heading">{format(t`Create New Tenant`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(t`Add a new tenant organization to your Agent Harbor deployment.`)}
        </p>
      </div>

      <Show when={vm().error()}>
        <div
          class="rounded-lg border border-status-error/40 bg-status-error/10 p-4 text-sm text-primary"
          role="alert"
        >
          {vm().error()}
        </div>
      </Show>

      <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6`}>
        <form
          onSubmit={e => {
            e.preventDefault();
            void vm().submit();
          }}
          class="space-y-6"
        >
          <div>
            <label for="name" class="block text-sm font-medium text-primary">
              {format(t`Organization Name`)} <span class="text-status-error-text">*</span>
            </label>
            <input
              type="text"
              id="name"
              value={vm().name()}
              onInput={e => vm().setName(e.currentTarget.value)}
              placeholder={format(t`e.g., Acme Corporation`)}
              maxLength={255}
              required
              class="input mt-1 block w-full px-3"
            />
            <p class="mt-1 text-xs text-secondary">
              {format(t`The display name for this tenant organization.`)}
            </p>
          </div>

          <div>
            <label for="slug" class="block text-sm font-medium text-primary">
              {format(t`URL Slug`)} <span class="text-status-error-text">*</span>
            </label>
            <input
              type="text"
              id="slug"
              value={vm().slug()}
              onInput={e => vm().setSlug(e.currentTarget.value)}
              placeholder={format(t`e.g., acme-corp`)}
              maxLength={64}
              pattern="^[a-z]([a-z0-9-]*[a-z0-9])?$"
              required
              class="input mt-1 block w-full px-3 font-mono"
            />
            <p class="mt-1 text-xs text-secondary">
              {format(
                t`A unique, URL-safe identifier. Use lowercase letters, numbers, and hyphens only.`,
              )}
            </p>
          </div>

          <div class="flex justify-end space-x-3 border-t border-bdr pt-6">
            <A
              href="/admin/tenants"
              class="rounded-md border border-bdr bg-surface-overlay px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover"
            >
              {format(t`Cancel`)}
            </A>
            <button type="submit" disabled={vm().submitting()} class="btn btn-primary">
              <Show when={vm().submitting()}>
                <div class="me-2 h-4 w-4 animate-spin rounded-full border-2 border-current border-t-transparent" />
              </Show>
              {vm().submitting() ? format(t`Creating...`) : format(t`Create Tenant`)}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
