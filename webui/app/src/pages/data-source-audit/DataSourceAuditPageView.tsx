/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The data-source audit page (SDS6): recent history reads, step-ups and
 * step-up factor changes from the daemon's hash-chained audit log, rendered
 * from its page ViewModel.
 */

import { For, Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { SIGN_IN_COMMAND } from '../../lib/chat-history-access';
import { auditRow, chainLine, type DataSourceAuditPageVM } from './data-source-audit-page-vm';

export function DataSourceAuditPageView(props: { vm: DataSourceAuditPageVM }): JSX.Element {
  return (
    <main class="mx-auto max-w-5xl p-6" data-testid="data-source-audit">
      <h1 class="text-xl font-semibold text-heading">{format(t`Who read your history`)}</h1>
      <p class="mt-1 text-sm text-secondary">
        {format(
          t`Every read of your history, every step-up and every change to your step-up methods, newest first. The log is hash-chained, so an edited or removed record shows up as a broken chain.`,
        )}
      </p>
      <Show when={props.vm.settled()}>
        <Show
          when={props.vm.listing()}
          fallback={
            <p class="mt-4 text-sm text-secondary" data-testid="data-source-audit-unavailable">
              {format(
                t`The audit log is not available. To sign in, open the WebUI with this command:`,
              )}{' '}
              <code class="font-mono" dir="ltr">
                {SIGN_IN_COMMAND}
              </code>
            </p>
          }
        >
          {data => (
            <>
              <p class="mt-3 text-sm" data-testid="data-source-audit-chain">
                {chainLine(data())}
              </p>
              <table class="mt-3 w-full text-start text-xs">
                <thead class="text-secondary">
                  <tr>
                    <th class="py-1 pe-2">
                      {format(t({ comment: 'An audit table column.' })`Time`)}
                    </th>
                    <th class="py-1 pe-2">
                      {format(t({ comment: 'An audit table column.' })`Event`)}
                    </th>
                    <th class="py-1 pe-2">
                      {format(
                        t({
                          ctx: 'noun',
                          comment: 'An audit table column: allowed or denied, and why.',
                        })`Decision`,
                      )}
                    </th>
                    <th class="py-1 pe-2">
                      {format(t({ comment: 'An audit table column: who read.' })`Who`)}
                    </th>
                    <th class="py-1 pe-2">
                      {format(t({ comment: 'An audit table column: what was read.' })`What`)}
                    </th>
                    <th class="py-1 pe-2">
                      {format(t({ comment: 'An audit table column.' })`Details`)}
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={data().records.map(auditRow)}>
                    {row => (
                      <tr class="border-t border-bdr" data-testid="data-source-audit-record">
                        <td class="whitespace-nowrap py-1 pe-2 font-mono" dir="ltr">
                          {row.time}
                        </td>
                        <td class="py-1 pe-2" dir="ltr">
                          {row.event}
                        </td>
                        <td class="py-1 pe-2" dir="ltr">
                          {row.decision}
                        </td>
                        <td class="py-1 pe-2 font-mono" dir="ltr">
                          {row.who}
                        </td>
                        <td class="py-1 pe-2 font-mono" dir="ltr">
                          {row.what}
                        </td>
                        <td class="py-1 pe-2">{row.details}</td>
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
