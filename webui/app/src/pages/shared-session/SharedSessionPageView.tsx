/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The read-only shared-session page (Session-Sharing M4): the non-interactive
 * session shell, live or completed, or a note when the link names no session.
 * The live view tails the session's stream; a completed session replays the
 * same recorded events through the same timeline components.
 */

import { Show, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { SharedSessionView } from '../../components/task-details/SharedSessionView';
import type { SharedSessionPageVM } from './shared-session-page-vm';

export function SharedSessionPageView(props: { vm: SharedSessionPageVM }): JSX.Element {
  const vm = () => props.vm;
  return (
    <div class="flex h-full flex-col">
      <Show
        when={vm().sessionId()}
        fallback={
          <div class="p-6 text-sm text-muted" data-testid="shared-session-missing">
            {format(t`This share link is missing a session id.`)}
          </div>
        }
      >
        {id => {
          const owner = vm().ownerName();
          const scope = vm().shareScope();
          return (
            <SharedSessionView
              sessionId={id()}
              recording={vm().recording}
              subscribeToSessionEvents={vm().events}
              {...(owner !== undefined ? { ownerName: owner } : {})}
              {...(scope !== undefined ? { shareScope: scope } : {})}
            />
          );
        }}
      </Show>
    </div>
  );
}
