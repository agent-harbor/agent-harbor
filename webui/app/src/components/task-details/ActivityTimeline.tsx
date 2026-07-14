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
import type { SessionEvent } from '../../lib/api';
import { SPAN_ACTIVITY } from '@agent-harbor/webui-shared/lib/hit-test';

export { ActivityTimelineView };
export type { ActivityTimelineProps, ActivityTimelineViewProps };

function initialEventsFrom(props: ActivityTimelineProps): SessionEvent[] {
  const configured = props.initialEvents;
  return typeof configured === 'function' ? configured() : (configured ?? []);
}

function eventKey(event: SessionEvent): string {
  return JSON.stringify(event);
}

export function ActivityTimeline(props: ActivityTimelineProps) {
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
  // Most recent activity-text card id; a `link_spans` event applies to it.
  let lastActivityCardId: string | null = null;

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
    if (isActivityTextCard(card)) {
      lastActivityCardId = card.id;
    }
    return true;
  };

  // Attach a click-to-open source-map batch to the most recent activity-text
  // card so its detected file paths render as links.
  const applyLinkSpansEvent = (event: LinkSpansEvent): boolean => {
    if (event.source !== SPAN_ACTIVITY || lastActivityCardId === null) return false;
    const card = timelineVM.getCard(lastActivityCardId);
    if (!card) return false;
    timelineVM.updateCard(applyActivitySpansToCard(card, event));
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

  const handleSessionEvent = (event: SessionEvent) => {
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
      onBranch={handleBranch}
      {...(heroCardId() !== null
        ? {
            heroCardId: heroCardId(),
            heroElapsedMs: heroElapsedMs(),
            heroIsRunning: heroVM.state === 'active',
            onHeroStop: handleHeroStop,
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
