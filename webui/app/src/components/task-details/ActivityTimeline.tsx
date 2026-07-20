/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createMemo, createRenderEffect, createSignal, onCleanup } from 'solid-js';
import { isServer } from 'solid-js/web';
import { isTerminalStatus } from '@agent-harbor/sse-client';

import {
  ActivityTimelineView,
  type ActivityTimelineProps,
  type ActivityTimelineViewProps,
} from '@agent-harbor/webui-shared/components/task-details/ActivityTimeline';

import {
  activityCardDedupKey,
  applyActivitySpansToCard,
  convertSessionEventToCard,
  isActivityTextCard,
  type SSEConnectionState,
} from '../../hooks/useActivityTimeline';
import { ActivityTimelineVM } from '../../viewmodel/activity-timeline-vm';
import { HeroCardVM } from '../../viewmodel/hero-card-vm';
import { subscribeToSession } from '../../lib/sse-manager.js';
// Import the runtime guard from the package directly (not the app's `lib/api`
// re-export) so tests that mock `lib/api` still see the real, pure guard.
import { isLinkSpansEvent, type LinkSpansEvent } from '@agent-harbor/rest-client';
import type { SessionEvent, SessionStatus } from '../../lib/api';
import { SPAN_ACTIVITY } from '@agent-harbor/webui-shared/lib/hit-test';

export { ActivityTimelineView };
export type { ActivityTimelineProps, ActivityTimelineViewProps };

/**
 * Read-Only Viewer (Session-Sharing M4): the owner's timeline reused in a
 * non-interactive shared view. When `readOnly` is set the connected wrapper
 * suppresses every interactive affordance — branch insertion points (no
 * `onBranch` reaches the view, whose `<Show when={... && props.onBranch}>`
 * gate then hides them) and the hero "stop" control — while still streaming
 * and rendering the exact same cards the owner sees.
 */
export type ReadOnlyActivityTimelineProps = ActivityTimelineProps & { readOnly?: boolean };

function initialEventsFrom(props: ActivityTimelineProps): SessionEvent[] {
  const configured = props.initialEvents;
  return typeof configured === 'function' ? configured() : (configured ?? []);
}

function eventKey(event: SessionEvent): string {
  return JSON.stringify(event);
}

export function ActivityTimeline(props: ReadOnlyActivityTimelineProps) {
  const [isLoading, setIsLoading] = createSignal(true);
  const [error, setError] = createSignal<Error | null>(null);
  const [connectionState, setConnectionState] = createSignal<SSEConnectionState>('disconnected');
  const [updateTrigger, setUpdateTrigger] = createSignal(0);
  const [isAutoFollowPaused, setIsAutoFollowPaused] = createSignal(false);
  const [heroElapsedMs, setHeroElapsedMs] = createSignal(0);
  const [heroCardId, setHeroCardId] = createSignal<string | null>(null);
  const [heroIsRunning, setHeroIsRunning] = createSignal(false);
  const [streamTerminalStatus, setStreamTerminalStatus] = createSignal<SessionStatus | null>(null);
  const hydratedInitialEventKeys = new Set<string>();
  let unsubscribe: (() => void) | null = null;
  let connectedTimer: ReturnType<typeof setTimeout> | null = null;
  let subscribedSessionId: string | null = null;
  let observedSessionId: string | null = null;
  const renderedCardKeys = new Set<string>();
  // Most recent activity-text card id; a `link_spans` event applies to it.
  let lastActivityCardId: string | null = null;
  // REST hydration and SSE history replay are independent. A replayed source
  // map can therefore arrive just before its recent-events activity card.
  // Preserve those spans until the delayed card is available instead of
  // dropping a valid click-to-open mapping.
  const pendingActivityLinkSpans: LinkSpansEvent[] = [];

  const triggerUpdate = () => setUpdateTrigger(value => value + 1);

  const timelineVM = new ActivityTimelineVM({
    onCardSelect: triggerUpdate,
    onScrollRequest: triggerUpdate,
    onAutoFollowChange: isFollowing => {
      setIsAutoFollowPaused(!isFollowing);
      triggerUpdate();
    },
    onForkChange: triggerUpdate,
    onSearchChange: triggerUpdate,
  });

  const timeline = createMemo(() => {
    updateTrigger();
    return timelineVM;
  });

  const heroVM = new HeroCardVM({
    onStop: () => {
      props.onHeroStop?.();
    },
  });

  const applyLinkSpansToCard = (cardId: string, event: LinkSpansEvent): boolean => {
    const card = timelineVM.getCard(cardId);
    if (!card) return false;
    timelineVM.updateCard(applyActivitySpansToCard(card, event));
    return true;
  };

  const addCardIfNew = (card: ReturnType<typeof convertSessionEventToCard>): boolean => {
    if (!card) return false;
    const key = activityCardDedupKey(card, props.sessionId);
    if (renderedCardKeys.has(key)) return false;
    renderedCardKeys.add(key);
    timelineVM.addCard(card);
    if (isActivityTextCard(card)) {
      lastActivityCardId = card.id;
      for (const event of pendingActivityLinkSpans.splice(0)) {
        applyLinkSpansToCard(card.id, event);
      }
    }
    return true;
  };

  // Attach a click-to-open source-map batch to the most recent activity-text
  // card so its detected file paths render as links.
  const applyLinkSpansEvent = (event: LinkSpansEvent): boolean => {
    if (event.source !== SPAN_ACTIVITY) return false;
    if (lastActivityCardId === null || !applyLinkSpansToCard(lastActivityCardId, event)) {
      pendingActivityLinkSpans.push(event);
      return false;
    }
    return true;
  };

  const cleanupSubscription = () => {
    if (connectedTimer) {
      clearTimeout(connectedTimer);
      connectedTimer = null;
    }
    if (unsubscribe) {
      unsubscribe();
      unsubscribe = null;
    }
    subscribedSessionId = null;
    setConnectionState('disconnected');
  };

  const sessionIsTerminal = () =>
    isTerminalStatus(streamTerminalStatus() ?? props.sessionStatus ?? '');

  const enterTerminalState = (status: SessionStatus) => {
    setStreamTerminalStatus(status);
    cleanupSubscription();
    setIsLoading(false);
    if (heroVM.state === 'active') {
      heroVM.complete();
      setHeroElapsedMs(heroVM.elapsedMs);
    }
    setHeroIsRunning(false);
    triggerUpdate();
    props.onSessionTerminal?.(status);
  };

  const hydrateInitialEvents = (events: SessionEvent[]) => {
    if (events.length === 0) return;

    let changed = false;
    for (const event of events) {
      const key = eventKey(event);
      if (hydratedInitialEventKeys.has(key)) continue;
      hydratedInitialEventKeys.add(key);

      if (isLinkSpansEvent(event)) {
        if (applyLinkSpansEvent(event)) changed = true;
        continue;
      }

      const card = convertSessionEventToCard(event);
      if (addCardIfNew(card)) {
        changed = true;
      }
    }

    setIsLoading(false);
    if (changed) {
      triggerUpdate();
    }
  };

  const handleSessionEvent = (sourceSessionId: string, event: SessionEvent) => {
    // An unsubscribe cannot recall a callback that is already queued. Ignore it
    // when the route has moved to another focused session so stale activity or
    // a stale terminal event cannot mutate the new session's ViewModels.
    if (sourceSessionId !== props.sessionId) return;

    if (event.type === 'status' && isTerminalStatus(event.status)) {
      enterTerminalState(event.status as SessionStatus);
      return;
    }

    if (sessionIsTerminal()) return;

    if (connectionState() !== 'connected') {
      setConnectionState('connected');
      setIsLoading(false);
    }

    if (isLinkSpansEvent(event)) {
      if (applyLinkSpansEvent(event)) {
        triggerUpdate();
      }
      return;
    }

    const card = convertSessionEventToCard(event);
    if (addCardIfNew(card)) {
      triggerUpdate();
    }
  };

  const subscribe = (sessionId: string) => {
    if (unsubscribe && subscribedSessionId === sessionId) {
      return;
    }

    cleanupSubscription();
    subscribedSessionId = sessionId;
    setError(null);
    setIsLoading(!timelineVM.hasCards);
    setConnectionState('connecting');

    const subscriber = props.subscribeToSessionEvents ?? subscribeToSession;
    try {
      const nextUnsubscribe = subscriber(sessionId, event => handleSessionEvent(sessionId, event));
      // A host-provided subscriber may synchronously deliver its current
      // terminal status before returning the close handle. In that case
      // enterTerminalState() has already invalidated this subscription, so
      // close the returned handle immediately and never arm the timer.
      if (subscribedSessionId !== sessionId || sessionIsTerminal()) {
        nextUnsubscribe();
        return;
      }
      unsubscribe = nextUnsubscribe;
      connectedTimer = setTimeout(() => {
        if (connectionState() === 'connecting') {
          setConnectionState('connected');
          setIsLoading(false);
        }
      }, 1000);
    } catch (err) {
      subscribedSessionId = null;
      const nextError = err instanceof Error ? err : new Error(String(err));
      setError(nextError);
      setConnectionState('error');
      setIsLoading(false);
      console.error('[ActivityTimeline] SSE error:', nextError);
    }
  };

  const resetForSession = (sessionId: string) => {
    if (sessionId === observedSessionId) return;

    cleanupSubscription();
    observedSessionId = sessionId;
    setStreamTerminalStatus(null);
    hydratedInitialEventKeys.clear();
    renderedCardKeys.clear();
    pendingActivityLinkSpans.splice(0);
    timelineVM.clearCards();
    heroVM.clearCard();
    setHeroCardId(null);
    setHeroElapsedMs(0);
    setHeroIsRunning(false);
    setError(null);
    setIsLoading(true);
  };

  createRenderEffect(() => {
    if (isServer) return;
    resetForSession(props.sessionId);
    hydrateInitialEvents(initialEventsFrom(props));
  });

  createRenderEffect(() => {
    if (isServer) return;
    const sessionId = props.sessionId;
    resetForSession(sessionId);

    if (sessionId && !sessionIsTerminal()) {
      subscribe(sessionId);
    } else {
      cleanupSubscription();
      setIsLoading(false);
    }
  });

  onCleanup(cleanupSubscription);

  const heroInterval = setInterval(() => {
    if (heroVM.state === 'active') {
      heroVM.tick(Date.now());
      setHeroElapsedMs(heroVM.elapsedMs);
    }
  }, 1000);
  onCleanup(() => clearInterval(heroInterval));

  createRenderEffect(() => {
    if (isServer) return;
    updateTrigger();
    const cards = timelineVM.cards;
    const state = connectionState();
    const isActive = !sessionIsTerminal() && (state === 'connected' || state === 'connecting');

    if (isActive && cards.length > 0) {
      const lastCard = cards[cards.length - 1]!;
      if (lastCard.id !== heroCardId()) {
        heroVM.setCard(lastCard.id, lastCard.type, lastCard.timestamp.getTime());
        setHeroCardId(lastCard.id);
        setHeroElapsedMs(heroVM.elapsedMs);
        setHeroIsRunning(true);
      }
      return;
    }

    if (!isActive && heroCardId() !== null && heroVM.state === 'active') {
      heroVM.complete();
      setHeroElapsedMs(heroVM.elapsedMs);
      setHeroIsRunning(false);
      triggerUpdate();
    }
  });

  const handleHeroStop = () => {
    if (sessionIsTerminal()) return;
    if (heroVM.canStop) {
      heroVM.stop();
      setHeroIsRunning(false);
      return;
    }
    props.onHeroStop?.();
  };

  const handleEventSelect = (eventId: string) => {
    timelineVM.selectCard(eventId);
    triggerUpdate();
    props.onEventSelect?.(eventId);
  };

  const handleJumpToLatest = () => {
    timelineVM.enableAutoFollow();
    setIsAutoFollowPaused(false);
    triggerUpdate();
  };

  const handleScroll = (scrollTop: number, scrollHeight: number, clientHeight: number) => {
    timelineVM.updateScrollPosition(scrollTop, scrollHeight - clientHeight);
    setIsAutoFollowPaused(!timelineVM.isAutoFollowing);
    triggerUpdate();
  };

  const handleBranch = (position: number, momentId?: string) => {
    const forkPosition = Math.max(0, position - 1);
    timelineVM.setForkPosition(forkPosition);
    triggerUpdate();

    // BranchInsertionPoint only reports its position. Recover the durable
    // timeline moment from the selected card so route-level branching never
    // loses the snapshot identity when the shared view invokes this adapter.
    props.onBranch?.(position, momentId ?? timelineVM.cards[forkPosition]?.id);
  };

  return (
    <ActivityTimelineView
      sessionId={props.sessionId}
      timeline={timeline()}
      updateTrigger={updateTrigger()}
      isLoading={isLoading()}
      connectionState={connectionState()}
      error={error()}
      isAutoFollowPaused={isAutoFollowPaused()}
      unseenEventCount={0}
      onEventSelect={handleEventSelect}
      onJumpToLatest={handleJumpToLatest}
      onScroll={handleScroll}
      {...(props.readOnly ? {} : { onBranch: handleBranch })}
      {...(heroCardId() !== null
        ? {
            heroCardId: heroCardId(),
            heroElapsedMs: heroElapsedMs(),
            heroIsRunning: heroIsRunning(),
            // Read-only viewers never get the hero "stop" affordance.
            ...(props.readOnly ? {} : { onHeroStop: handleHeroStop }),
          }
        : {})}
      {...(props.onAnswerQuestion !== undefined
        ? { onAnswerQuestion: props.onAnswerQuestion }
        : {})}
      {...(props.onOpenFileLink !== undefined ? { onOpenFileLink: props.onOpenFileLink } : {})}
      {...(props.class !== undefined ? { class: props.class } : {})}
      {...(props.enableVirtualScroll !== undefined
        ? { enableVirtualScroll: props.enableVirtualScroll }
        : {})}
      {...(props.virtualScrollThreshold !== undefined
        ? { virtualScrollThreshold: props.virtualScrollThreshold }
        : {})}
    />
  );
}

export default ActivityTimeline;
