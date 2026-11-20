/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionCard — the dashboard's connected session card.
 *
 * It reads the dashboard's contexts (SessionContext, DraftContext,
 * FocusContext, ToastContext) for the card's selection, Stop, Cancel and
 * notices, and renders `LiveSessionCard`, which follows the session's events
 * and renders the pure SessionCardView. Consumers pass `{ session: Session }`.
 */

import { createMemo } from 'solid-js';

import { type Session } from '../../../lib/api.js';
import { useSession } from '../../../contexts/SessionContext';
import { useDrafts } from '../../../contexts/DraftContext';
import { useFocus } from '../../../contexts/FocusContext';
import { useToast } from '../../../contexts/ToastContext';
import { LiveSessionCard } from './LiveSessionCard';

type SessionCardProps = {
  session: Session;
};

export const SessionCard = (props: SessionCardProps) => {
  const { filteredSessions, stopSession, cancelSession, selectedSessionId, setSelectedSessionId } =
    useSession();
  const { drafts } = useDrafts();
  const { keyboardSelectedIndex, setKeyboardSelectedIndex, setSessionFocus } = useFocus();
  const { addToast } = useToast();

  const session = () => props.session;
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

  return (
    <LiveSessionCard
      session={session()}
      isSelected={isSelected()}
      onSelect={handleSelect}
      onStop={handleStop}
      onCancel={handleCancel}
      notify={(kind, message) => addToast(kind, message)}
    />
  );
};
