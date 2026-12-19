/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Show, type JSX } from 'solid-js';

import { Present } from './Present';
import { format, t } from '../../l10n';
import type { SessionUpgradeState } from '../../viewmodel/session-upgrade-state-vm.js';

export interface SessionUpgradeBadgesProps {
  /** From `sessionUpgradeState`; nothing is shown for `null`. */
  state: SessionUpgradeState | null | undefined;
  class?: string;
}

const BADGE = 'inline-flex flex-none items-center rounded border px-1.5 py-0.5 leading-none';

/**
 * A running session's upgrade state and `reconnecting`, as badges beside its
 * status: on the session list's cards and on the session page. The session
 * stays `running` through both; these never replace its status.
 */
export function SessionUpgradeBadges(props: SessionUpgradeBadgesProps): JSX.Element {
  return (
    <Present when={props.state}>
      {state => (
        <span class={`inline-flex min-w-0 flex-wrap items-center gap-1.5 ${props.class ?? ''}`}>
          <Show when={state().reconnecting}>
            <span
              class={`${BADGE} border-status-queued/25 bg-status-queued-bg text-status-queued-text`}
              title={format(
                t`The daemon restarted; the session's recorder still runs and is expected to reconnect`,
              )}
              data-testid="session-reconnecting"
            >
              {format(t({ ctx: 'session state badge' })`reconnecting`)}
            </span>
          </Show>
          <Present when={state().upgrade}>
            {upgrade => (
              <span
                class={`${BADGE} ${
                  upgrade().kind === 'agent-pending'
                    ? 'border-status-warning/25 bg-status-warning-bg text-status-warning-text'
                    : 'border-bdr bg-surface-hover text-secondary'
                }`}
                title={
                  upgrade().kind === 'agent-pending'
                    ? format(
                        t`A new launch of this agent would run a newer executable; \`ah upgrade status\` probes its version`,
                      )
                    : format(
                        t`The session runs on an older Agent Harbor build; it moves to the installed one when its agent next restarts`,
                      )
                }
                data-testid="session-upgrade-state"
                data-kind={upgrade().kind}
              >
                {upgrade().label}
              </span>
            )}
          </Present>
        </span>
      )}
    </Present>
  );
}

export default SessionUpgradeBadges;
