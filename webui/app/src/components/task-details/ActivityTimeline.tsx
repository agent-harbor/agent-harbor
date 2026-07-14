/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createMemo, createRenderEffect, createSignal, onCleanup } from 'solid-js';
import { isServer } from 'solid-js/web';

import {
  ActivityTimelineView,
  type ActivityTimelineProps,
  type ActivityTimelineViewProps,
} from '@agent-harbor/webui-shared/components/task-details/ActivityTimeline';

import {
  activityCardDedupKey,
  convertSessionEventToCard,
  type SSEConnectionState,
} from '../../hooks/useActivityTimeline';
import { ActivityTimelineVM } from '../../viewmodel/activity-timeline-vm';
import { HeroCardVM } from '../../viewmodel/hero-card-vm';
import { subscribeToSession } from '../../lib/sse-manager.js';
import type { SessionEvent } from '../../lib/api';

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
  const hydratedInitialEventKeys = new Set<string>();
  let unsubscribe: (() => void) | null = null;
  let connectedTimer: ReturnType<typeof setTimeout> | null = null;
  let subscribedSessionId: string | null = null;
  const renderedCardKeys = new Set<string>();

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

  const addCardIfNew = (card: ReturnType<typeof convertSessionEventToCard>): boolean => {
    if (!card) return false;
    const key = activityCardDedupKey(card, props.sessionId);
    if (renderedCardKeys.has(key)) return false;
    renderedCardKeys.add(key);
    timelineVM.addCard(card);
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

  const hydrateInitialEvents = (events: SessionEvent[]) => {
    if (events.length === 0) return;

    let changed = false;
    for (const event of events) {
      const key = eventKey(event);
      if (hydratedInitialEventKeys.has(key)) continue;
      hydratedInitialEventKeys.add(key);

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

  const handleSessionEvent = (event: SessionEvent) => {
    if (connectionState() !== 'connected') {
      setConnectionState('connected');
      setIsLoading(false);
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
      unsubscribe = subscriber(sessionId, handleSessionEvent);
      connectedTimer = setTimeout(() => {
        if (connectionState() === 'connecting') {
          setConnectionState('connected');
          setIsLoading(false);
        }
      }, 1000);
    } catch (err) {
      const nextError = err instanceof Error ? err : new Error(String(err));
      setError(nextError);
      setConnectionState('error');
      setIsLoading(false);
      console.error('[ActivityTimeline] SSE error:', nextError);
    }
  };

  createRenderEffect(() => {
    if (isServer) return;
    hydrateInitialEvents(initialEventsFrom(props));
  });

  createRenderEffect(() => {
    if (isServer) return;
    const sessionId = props.sessionId;
    if (sessionId) {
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
    const isActive = state === 'connected' || state === 'connecting';

    if (isActive && cards.length > 0) {
      const lastCard = cards[cards.length - 1]!;
      if (lastCard.id !== heroCardId()) {
        heroVM.setCard(lastCard.id, lastCard.type, lastCard.timestamp.getTime());
        setHeroCardId(lastCard.id);
        setHeroElapsedMs(heroVM.elapsedMs);
      }
      return;
    }

    if (!isActive && heroCardId() !== null) {
      heroVM.complete();
      setHeroElapsedMs(heroVM.elapsedMs);
    }
  });

  const handleHeroStop = () => {
    if (heroVM.canStop) {
      heroVM.stop();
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
    timelineVM.setForkPosition(Math.max(0, position - 1));
    triggerUpdate();
    props.onBranch?.(position, momentId);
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
            heroIsRunning: heroVM.state === 'active',
            // Read-only viewers never get the hero "stop" affordance.
            ...(props.readOnly ? {} : { onHeroStop: handleHeroStop }),
          }
        : {})}
      {...(props.onAnswerQuestion !== undefined
        ? { onAnswerQuestion: props.onAnswerQuestion }
        : {})}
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
