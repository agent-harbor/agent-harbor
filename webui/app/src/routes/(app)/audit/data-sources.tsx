/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The data-source audit view (SDS6): recent history reads, step-ups and
 * step-up factor changes from the daemon's hash-chained audit log
 * (`GET /api/v1/audit/data-sources`, the same listing as
 * `ah audit data-sources`). The page shows ids, counts and grants, never
 * content.
 */

import { Title } from '@solidjs/meta';
import { For, Show, createResource, onMount, createSignal, type JSX } from 'solid-js';

import {
  type DataSourceAuditListing,
  auditPrincipalLabel,
  fetchDataSourceAudit,
} from '../../../lib/data-access';

export default function DataSourceAuditPage(): JSX.Element {
  // Fetch in the browser only: the listing needs the WebUI's session cookie.
  const [mounted, setMounted] = createSignal(false);
  onMount(() => setMounted(true));
  const [listing] = createResource<DataSourceAuditListing | null, boolean>(mounted, async ready =>
    ready ? fetchDataSourceAudit() : null,
  );

  return (
    <main class="mx-auto max-w-5xl p-6" data-testid="data-source-audit">
      <Title>Data-source audit - Agent Harbor</Title>
      <h1 class="text-lg font-semibold text-primary">Who read your history</h1>
      <p class="mt-1 text-sm text-secondary">
        Every read of your history, every step-up and every change to your step-up methods, newest
        first. The log is hash-chained, so an edited or removed record shows up as a broken chain.
      </p>
      <Show when={mounted() && !listing.loading}>
        <Show
          when={listing()}
          fallback={
            <p class="mt-4 text-sm text-secondary" data-testid="data-source-audit-unavailable">
              The audit log is not available. Open the WebUI with{' '}
              <code class="font-mono">ah webui --open</code> to sign in.
            </p>
          }
        >
          {data => (
            <>
              <p class="mt-3 text-sm" data-testid="data-source-audit-chain">
                {data().chain?.verified
                  ? 'Audit chain: verified.'
                  : `Audit chain: BROKEN (${data().chain?.brokenAt ?? 'unknown link'}).`}
              </p>
              <table class="mt-3 w-full text-left text-xs">
                <thead class="text-secondary">
                  <tr>
                    <th class="py-1 pr-2">Time</th>
                    <th class="py-1 pr-2">Event</th>
                    <th class="py-1 pr-2">Decision</th>
                    <th class="py-1 pr-2">Who</th>
                    <th class="py-1 pr-2">What</th>
                    <th class="py-1 pr-2">Details</th>
                  </tr>
                </thead>
                <tbody>
                  <For each={data().records}>
                    {record => (
                      <tr class="border-t border-bdr" data-testid="data-source-audit-record">
                        <td class="py-1 pr-2 font-mono">{record.decidedAt}</td>
                        <td class="py-1 pr-2">{record.verb}</td>
                        <td class="py-1 pr-2">{`${record.decision} (${record.reason})`}</td>
                        <td class="py-1 pr-2 font-mono">{auditPrincipalLabel(record)}</td>
                        <td class="py-1 pr-2 font-mono">{record.resource ?? '-'}</td>
                        <td class="py-1 pr-2">
                          {record.verb === 'data-source.read'
                            ? `${record.detail?.itemCount ?? 0} items, ${record.detail?.bytes ?? 0} bytes, ${
                                record.detail?.maskingLifted
                                  ? 'unmasked'
                                  : `${record.detail?.masked ?? 0} masked`
                              }`
                            : (record.detail?.method ?? '')}
                        </td>
                      </tr>
                    )}
                  </For>
                </tbody>
              </table>
            </>
          )}
        </Show>
      </Show>
    </main>
  );
}
