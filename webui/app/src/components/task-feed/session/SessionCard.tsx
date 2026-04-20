/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionCard — Connected wrapper component.
 *
 * This component reads from SolidJS contexts (SessionContext, DraftContext,
 * FocusContext) and the useSessionLiveActivity hook, then delegates all
 * rendering to the pure SessionCardView via a SessionCardVM.
 *
 * Consumers import `SessionCard` with the same props interface as before:
 * `{ session: Session }`. This is a drop-in replacement for the original
 * monolithic component.
 */

import { createMemo, createResource } from 'solid-js';

import { Session, apiClient } from '../../../lib/api.js';
import { useSession } from '../../../contexts/SessionContext';
import { useDrafts } from '../../../contexts/DraftContext';
import { useFocus } from '../../../contexts/FocusContext';
import { useSessionLiveActivity } from './useSessionLiveActivity';
import { SessionCardView } from './SessionCardView';
import { SessionCardVM } from '../../../viewmodel/session-card-vm';
import { formatDiffSummary } from '../../../viewmodel/task-diff-summary-vm';

type SessionCardProps = {
  session: Session;
};

/**
 * Connected SessionCard wrapper.
 *
 * Reads context values, subscribes to live activity via SSE, constructs a
 * SessionCardVM, and passes the resulting view props to SessionCardView.
 */
export const SessionCard = (props: SessionCardProps) => {
  const { filteredSessions, stopSession, cancelSession, selectedSessionId, setSelectedSessionId } =
    useSession();
  const { drafts } = useDrafts();
  const { keyboardSelectedIndex, setKeyboardSelectedIndex, setSessionFocus } = useFocus();

  const session = () => props.session;
  const { sessionStatus, liveActivityLines, canStop, canCancel } = useSessionLiveActivity(session);

  // Compute the card's global index among all items (drafts + sessions)
  const sessionIndex = createMemo(() => {
    const sessions = filteredSessions();
    return sessions.findIndex(item => item.id === session().id);
  });

  const globalIndex = createMemo(() => {
    const idx = sessionIndex();
    if (idx < 0) return idx;
    return drafts().length + idx;
  });

  const isSelected = createMemo(() => {
    const idx = globalIndex();
    return selectedSessionId() === session().id || (idx >= 0 && keyboardSelectedIndex() === idx);
  });

  const handleSelect = () => {
    const idx = globalIndex();
    if (idx < 0) return;
    setKeyboardSelectedIndex(idx);
    setSessionFocus(session().id);
    setSelectedSessionId(session().id);
  };

  const handleStop = () => {
    void stopSession(session().id);
  };

  const handleCancel = () => {
    cancelSession(session().id);
  };

  // Terminal statuses for which we fetch diff data
  const TERMINAL_STATUSES = new Set(['completed', 'failed', 'cancelled', 'stopped']);

  const isTerminal = createMemo(() => TERMINAL_STATUSES.has(sessionStatus()));

  // Fetch diff data for terminal sessions to populate changeSummary
  const [diffData] = createResource(
    () => (isTerminal() ? session().id : null),
    async (id: string) => {
      try {
        return await apiClient.getTaskDiff(id);
      } catch {
        return null;
      }
    },
  );

  const changeSummary = createMemo((): string | undefined => {
    const data = diffData();
    if (!data || !isTerminal()) return undefined;
    if (data.filesChanged === 0 && data.linesAdded === 0 && data.linesRemoved === 0) {
      return undefined;
    }
    return formatDiffSummary(data.filesChanged, data.linesAdded, data.linesRemoved);
  });

  // Build the VM reactively — SolidJS will re-run this memo when any
  // upstream signal changes, producing fresh view props.
  const viewProps = createMemo(() => {
    const vm = new SessionCardVM({
      session: session(),
      isSelected: isSelected(),
      sessionStatus: sessionStatus(),
      activityLines: liveActivityLines(),
      canStop: canStop(),
      canCancel: canCancel(),
      changeSummary: changeSummary(),
      onSelect: handleSelect,
      onStop: handleStop,
      onCancel: handleCancel,
    });
    return vm.viewProps;
  });

  return <SessionCardView {...viewProps()} />;
};
