/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sessions launched on the fleet from this page (Self-Hosted-Fleet M14),
 * each with where it runs: the connected server the local daemon created it
 * on and the executor that server placed it on. A fleet session runs on the
 * hub, not on this machine; the notice reports the launch at once, and the
 * session list shows the session (with the same origin) once the daemon's
 * lifecycle index has it (Self-Hosted-Fleet M15).
 */

import { For, Show } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { useDrafts } from '../../contexts/DraftContext';

export const FleetLaunchNotices = () => {
  const { fleetLaunches } = useDrafts();
  return (
    <Show when={fleetLaunches().length > 0}>
      <ul class="mb-4 space-y-2" aria-label={format(t`Sessions launched on the fleet`)}>
        <For each={fleetLaunches()}>
          {origin => {
            // Bare identifiers for the messages' placeholders (§ Message API, Arguments).
            const server = origin.server;
            const executor = origin.executorId;
            const session = origin.sessionId;
            return (
              <li
                data-testid="fleet-launch-notice"
                data-session-id={origin.sessionId}
                data-server={origin.server}
                data-executor={origin.executorId ?? ''}
                class="rounded-lg border border-bdr bg-surface-card px-3 py-2 text-xs text-secondary"
              >
                <span class="font-semibold text-primary">
                  {format(
                    t({ comment: 'server: the connected server name' })`Started on ${server}`,
                  )}
                </span>
                <span class="mx-1">·</span>
                <span data-testid="fleet-launch-executor">
                  {executor
                    ? format(t({ comment: 'executor: an executor ID' })`executor ${executor}`)
                    : format(t`the server's choice`)}
                </span>
                <span class="mx-1">·</span>
                <span class="font-mono" title={session}>
                  {format(t({ comment: 'session: a session ID' })`session ${session}`)}
                </span>
              </li>
            );
          }}
        </For>
      </ul>
    </Show>
  );
};
