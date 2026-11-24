/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The data-source audit page (SDS6): recent history reads, step-ups and
 * step-up factor changes from the daemon's hash-chained audit log, rendered
 * from its page ViewModel.
 */

import { For, Show, type JSX } from 'solid-js';

import { auditRow, chainLine, type DataSourceAuditPageVM } from './data-source-audit-page-vm';

export function DataSourceAuditPageView(props: { vm: DataSourceAuditPageVM }): JSX.Element {
  return (
    <main class="mx-auto max-w-5xl p-6" data-testid="data-source-audit">
      <h1 class="text-xl font-semibold text-heading">Who read your history</h1>
      <p class="mt-1 text-sm text-secondary">
        Every read of your history, every step-up and every change to your step-up methods, newest
        first. The log is hash-chained, so an edited or removed record shows up as a broken chain.
      </p>
      <Show when={props.vm.settled()}>
        <Show
          when={props.vm.listing()}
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
                {chainLine(data())}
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
                  <For each={data().records.map(auditRow)}>
                    {row => (
                      <tr class="border-t border-bdr" data-testid="data-source-audit-record">
                        <td class="py-1 pr-2 font-mono">{row.time}</td>
                        <td class="py-1 pr-2">{row.event}</td>
                        <td class="py-1 pr-2">{row.decision}</td>
                        <td class="py-1 pr-2 font-mono">{row.who}</td>
                        <td class="py-1 pr-2 font-mono">{row.what}</td>
                        <td class="py-1 pr-2">{row.details}</td>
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
