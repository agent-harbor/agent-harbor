/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The budget approval card on a task-details page whose focused session is
 * `paused_by_budget` (specs/Spend-Circuit-Breakers.md § "Resuming via CLI,
 * REST, and WebUI"). It wires {@link BudgetPauseCard} to the app: the pause
 * comes from the session's inbox item, the approval goes through the inbox
 * context (which re-reads the inbox and the session list after it), and
 * Cancel Session is the app's confirmed cancellation.
 */

import { useContext, type JSX } from 'solid-js';

import { SessionContext } from '../../contexts/SessionContext';
import { useInbox } from '../../contexts/InboxContext';
import { BudgetPauseCard } from './BudgetPauseCard';

export function SessionBudgetPause(props: { sessionId: string }): JSX.Element {
  const inbox = useInbox();
  const sessions = useContext(SessionContext);
  return (
    <BudgetPauseCard
      sessionId={props.sessionId}
      item={inbox?.budgetItemFor(props.sessionId) ?? undefined}
      serverNowMs={inbox?.serverNow() ?? Date.now()}
      approve={async request => {
        if (!inbox) throw new Error('The inbox is not available on this page.');
        return inbox.approveBudget(props.sessionId, request);
      }}
      onStale={() => inbox?.refresh()}
      {...(sessions ? { onCancel: () => sessions.cancelSession(props.sessionId) } : {})}
    />
  );
}
