/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createMemo, createSignal, onCleanup, onMount } from 'solid-js';

import type { Session, SessionEvent } from '../../../lib/api.js';
import { useSessionCardServices } from '../../../contexts/SessionCardServicesContext';
import { dashboardLiveSlots } from '~/lib/live-slots';
import {
  type LiveActivityState,
  applyEventToActivity,
  formatActivityRow,
  initialActivityFromRecentEvents,
  isActiveStatus,
} from '@agent-harbor/webui-shared/state/types/index';
import { awaitingInputAfter } from '@agent-harbor/webui-shared/lib/queued-instructions';

export const useSessionLiveActivity = (session: () => Session) => {
  // The page's event subscription (its services), or the app's.
  const { subscribe: subscribeToSession } = useSessionCardServices();
  const [liveActivityState, setLiveActivityState] = createSignal<LiveActivityState>(
    initialActivityFromRecentEvents(session().recent_events as any),
  );
  const [awaitingInput, setAwaitingInput] = createSignal(session().awaiting_input ?? false);
  const [awaitingInputSource, setAwaitingInputSource] = createSignal(
    session().awaiting_input_source,
  );
  const [sessionStatus, setSessionStatus] = createSignal(session().status);

  const liveActivityLines = createMemo(() => {
    const activity = liveActivityState();
    const allLines = activity.rows.flatMap(formatActivityRow);
    const lastThree = allLines.slice(-3);

    while (lastThree.length < 3) {
      lastThree.unshift('');
    }

    return lastThree;
  });

  const canStop = createMemo(() =>
    ['running', 'queued', 'provisioning', 'paused'].includes(sessionStatus()),
  );
  const canCancel = createMemo(() =>
    ['queued', 'provisioning', 'running', 'paused'].includes(sessionStatus()),
  );

  onMount(() => {
    if (typeof window === 'undefined') return;

    if (!isActiveStatus(session().status)) {
      return;
    }

    // A card follows its session's events only while it holds one of the
    // dashboard's few live slots (see `~/lib/live-slots`): the streams must
    // leave the browser's connections to the page's own requests.
    let unsubscribe: (() => void) | undefined;
    const releaseSlot = dashboardLiveSlots.request(() => {
      if (!import.meta.env.PROD) {
        console.log(`[SessionCard] Subscribing to SSE for session ${session().id}`);
      }
      unsubscribe = subscribeToSession(session().id, (event: SessionEvent) => {
        if (!import.meta.env.PROD) {
          console.log(`[SessionCard ${session().id}] SSE event received:`, event);
        }

        // The turn-end rules the task page's composer follows too (CARD-33).
        const awaiting = setAwaitingInput(current => awaitingInputAfter(current, event));
        if (event.type === 'session_awaiting_input') {
          setAwaitingInputSource('request' in event ? String(event.request) : undefined);
        } else if (!awaiting) {
          setAwaitingInputSource(undefined);
        }

        if (event.type === 'status') {
          if (!import.meta.env.PROD) {
            console.log(`[SessionCard ${session().id}] Updating status to:`, event.status);
          }
          setSessionStatus(event.status as Session['status']);
          return;
        }

        // Use the canonical applyEventToActivity function from LiveStore
        setLiveActivityState(current => {
          const nextState = applyEventToActivity(current, event);

          if (!import.meta.env.PROD) {
            console.log(`[SessionCard ${session().id}] Live activity rows:`, nextState.rows.length);
          }

          return nextState;
        });
      });
    });

    onCleanup(() => {
      if (!import.meta.env.PROD) {
        console.log(`[SessionCard] Unsubscribing from SSE for session ${session().id}`);
      }
      unsubscribe?.();
      unsubscribe = undefined;
      releaseSlot();
    });
  });

  return {
    sessionStatus,
    awaitingInput,
    awaitingInputSource,
    liveActivityLines,
    canStop,
    canCancel,
  };
};
