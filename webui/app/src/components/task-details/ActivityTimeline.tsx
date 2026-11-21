/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createRenderEffect, createSignal, onCleanup } from 'solid-js';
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
  createPendingActivityLinkSpansSlot,
  initialEventsForSession,
  isActivityTextCard,
  pairIntoExistingCard,
  planActivityLinkSpansHydration,
  sessionEventTimestampOrderKey,
  type SSEConnectionState,
} from '../../hooks/useActivityTimeline';
import { AgentQuestionLifecycle } from '@agent-harbor/webui-shared/components/task-details/cards/agent-question-lifecycle';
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

function initialEventsOwnerSessionIdFrom(props: ActivityTimelineProps): string | undefined {
  const configured = props.initialEventsOwnerSessionId;
  return typeof configured === 'function' ? configured() : configured;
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
  const questionLifecycle = new AgentQuestionLifecycle(sessionEventTimestampOrderKey);
  const hydratedInitialEventKeys = new Set<string>();
  let unsubscribe: (() => void) | null = null;
  let connectedTimer: ReturnType<typeof setTimeout> | null = null;
  let subscribedSessionId: string | null = null;
  let observedSessionId: string | undefined;
  const renderedCardKeys = new Set<string>();
  // The session's events in arrival order and the card each made or joined:
  // the feed presents them at the verbosity (specs/Activity-Feed-Presentation.md).
  const [presentedEvents, setPresentedEvents] = createSignal<SessionEvent[]>([]);
  const presentedEventKeys = new Set<string>();
  let presentedCardIds: Array<string | undefined> = [];
  let pendingEvents: SessionEvent[] = [];
  const recordEvent = (event: SessionEvent, card: ReturnType<typeof convertSessionEventToCard>) => {
    const key = eventKey(event);
    if (presentedEventKeys.has(key)) return;
    presentedEventKeys.add(key);
    presentedCardIds.push(card && timelineVM.getCard(card.id) ? card.id : undefined);
    pendingEvents.push(event);
  };
  const flushEvents = () => {
    if (pendingEvents.length === 0) return;
    const added = pendingEvents;
    pendingEvents = [];
    setPresentedEvents(list => [...list, ...added]);
  };
  // Most recent activity-text card id; a `link_spans` event applies to it.
  let lastActivityCardId: string | null = null;
  let lastLiveActivityCardId: string | null = null;
  // The session event stream and initial REST activity load independently. On
  // a fast replay, a source map can arrive before the card it annotates.
  const pendingActivityLinkSpans = createPendingActivityLinkSpansSlot();

  const triggerUpdate = () => setUpdateTrigger(value => value + 1);

  const createTimelineVM = () =>
    new ActivityTimelineVM({
      onCardSelect: triggerUpdate,
      onScrollRequest: triggerUpdate,
      onAutoFollowChange: isFollowing => {
        setIsAutoFollowPaused(!isFollowing);
        triggerUpdate();
      },
      onForkChange: triggerUpdate,
      onSearchChange: triggerUpdate,
    });

  let timelineVM = createTimelineVM();

  // A signal holding the session's VM, not a memo over it: the View dereferences it while it
  // renders (`timeline.hasFork`), and a memo can be read before it has run or after its owner
  // went. A signal always answers a VM, and readers are told when the VM is replaced (a new
  // session), as the memo did; card changes reach the View through `updateTrigger`.
  const [timeline, setTimeline] = createSignal<ActivityTimelineVM>(timelineVM);

  const heroVM = new HeroCardVM({
    onStop: () => {
      props.onHeroStop?.();
    },
  });

  const retainPendingActivityLinkSpans = (event: LinkSpansEvent) => {
    pendingActivityLinkSpans.retain(event);
  };

  const addCardIfNew = (
    card: ReturnType<typeof convertSessionEventToCard>,
    source: 'hydration' | 'live',
  ): boolean => {
    if (!card) return false;
    if (source === 'live' && isActivityTextCard(card)) {
      // REST can win the card race while the stream still supplies its source
      // map. Preserve the live ordering even when this card is deduplicated.
      lastActivityCardId = card.id;
      lastLiveActivityCardId = card.id;
    }
    const key = activityCardDedupKey(card, props.sessionId);
    if (renderedCardKeys.has(key)) return pairIntoExistingCard(timelineVM, card);
    renderedCardKeys.add(key);
    timelineVM.addCard(card);
    return true;
  };

  // Attach a click-to-open source-map batch to the most recent activity-text
  // card so its detected file paths render as links. If REST hydration has not
  // created that card yet, retain the early SSE batch instead of dropping it.
  const applyLinkSpansEvent = (
    event: LinkSpansEvent,
    targetCardId: string | null = lastActivityCardId,
  ): boolean => {
    if (event.source !== SPAN_ACTIVITY) return false;
    if (targetCardId === null) {
      retainPendingActivityLinkSpans(event);
      return false;
    }
    const card = timelineVM.getCard(targetCardId);
    if (!card) {
      if (targetCardId === lastActivityCardId) lastActivityCardId = null;
      retainPendingActivityLinkSpans(event);
      return false;
    }
    timelineVM.updateCard(applyActivitySpansToCard(card, event));
    return true;
  };

  const applyHydratedLinkSpansEvent = (event: LinkSpansEvent, targetCardId: string): boolean => {
    if (event.source !== SPAN_ACTIVITY) return false;
    const card = timelineVM.getCard(targetCardId);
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
    const scopedEvents = initialEventsForSession(
      events,
      props.sessionId,
      initialEventsOwnerSessionIdFrom(props),
    );
    if (scopedEvents.length === 0) return;

    let changed = false;
    const hydrationPlan = planActivityLinkSpansHydration(scopedEvents);
    for (const event of scopedEvents) {
      questionLifecycle.observe(event);
      const key = eventKey(event);
      const alreadyHydrated = hydratedInitialEventKeys.has(key);

      if (isLinkSpansEvent(event)) {
        if (event.source !== SPAN_ACTIVITY && !alreadyHydrated) {
          hydratedInitialEventKeys.add(key);
        }
        continue;
      }

      if (!alreadyHydrated) hydratedInitialEventKeys.add(key);

      const card = convertSessionEventToCard(event);
      if (!alreadyHydrated && addCardIfNew(card, 'hydration')) {
        changed = true;
      }
      recordEvent(event, card);
    }

    for (const { event, targetCardId } of hydrationPlan.assignments) {
      const key = eventKey(event);
      if (hydratedInitialEventKeys.has(key)) continue;
      if (applyHydratedLinkSpansEvent(event, targetCardId)) {
        hydratedInitialEventKeys.add(key);
        changed = true;
      }
    }

    // Correlate only after the complete REST batch is available so transport
    // arrival order cannot move a source map across its timestamp boundary.
    if (
      pendingActivityLinkSpans.replayForActivityEvents(
        hydrationPlan.activityEvents,
        applyLinkSpansEvent,
      )
    ) {
      changed = true;
    }
    lastActivityCardId =
      lastLiveActivityCardId !== null && timelineVM.getCard(lastLiveActivityCardId)
        ? lastLiveActivityCardId
        : hydrationPlan.latestActivityCardId;

    changed = questionLifecycle.apply(timelineVM) || changed;
    flushEvents();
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

    if (questionLifecycle.observe(event) && questionLifecycle.apply(timelineVM)) triggerUpdate();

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
    const added = addCardIfNew(card, 'live');
    recordEvent(event, card);
    flushEvents();
    if (added) {
      if (card?.type === 'agent-question') questionLifecycle.apply(timelineVM);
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
      const nextUnsubscribe = subscriber(sessionId, event => handleSessionEvent(sessionId, event), {
        replayRecentEvents: true,
      });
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

  const resetForSession = (sessionId: string | undefined) => {
    if (sessionId === observedSessionId) return;

    cleanupSubscription();
    observedSessionId = sessionId;
    setStreamTerminalStatus(null);
    hydratedInitialEventKeys.clear();
    questionLifecycle.clear();
    renderedCardKeys.clear();
    presentedEventKeys.clear();
    presentedCardIds = [];
    pendingEvents = [];
    setPresentedEvents([]);
    pendingActivityLinkSpans.clear();
    lastActivityCardId = null;
    lastLiveActivityCardId = null;
    timelineVM = createTimelineVM();
    setTimeline(timelineVM);
    setIsAutoFollowPaused(false);
    heroVM.clearCard();
    setHeroCardId(null);
    setHeroElapsedMs(0);
    setHeroIsRunning(false);
    setError(null);
    setIsLoading(true);
    triggerUpdate();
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

  onCleanup(() => {
    cleanupSubscription();
    pendingActivityLinkSpans.clear();
    lastActivityCardId = null;
    lastLiveActivityCardId = null;
  });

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

  // The scroll position is only recorded: whether the feed follows the bottom
  // is the View's follow-the-bottom (createStickToBottom, TDP-AREQ25), which
  // tells the user's scroll up from the feed's own scrolls and its growth. A
  // position test here paused it whenever a smooth scroll to the bottom was
  // overtaken by new content.
  const handleScroll = (scrollTop: number, scrollHeight: number, clientHeight: number) => {
    timelineVM.recordScrollPosition(scrollTop, scrollHeight - clientHeight);
    triggerUpdate();
  };
  const handleFollowChange = (following: boolean) => {
    if (following) timelineVM.enableAutoFollow();
    else timelineVM.disableAutoFollow();
    setIsAutoFollowPaused(!following);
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
      agentName={props.agentName}
      agentModel={props.agentModel}
      sessionId={props.sessionId}
      leading={props.leading}
      timeline={timeline()}
      // A stopped or interrupted (dormant) session's question stays
      // answerable: answering resumes it (Agent-Question-Automation,
      // inbox-on-stop).
      questionsResolved={
        sessionIsTerminal() &&
        !['stopped', 'interrupted'].includes(streamTerminalStatus() ?? props.sessionStatus ?? '')
      }
      updateTrigger={updateTrigger()}
      isLoading={isLoading()}
      connectionState={connectionState()}
      error={error()}
      isAutoFollowPaused={isAutoFollowPaused()}
      unseenEventCount={0}
      onEventSelect={handleEventSelect}
      onJumpToLatest={handleJumpToLatest}
      onScroll={handleScroll}
      onFollowChange={handleFollowChange}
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
      {...(!props.readOnly && props.onAnswerQuestion !== undefined
        ? { onAnswerQuestion: props.onAnswerQuestion }
        : {})}
      {...(props.onOpenFileLink !== undefined ? { onOpenFileLink: props.onOpenFileLink } : {})}
      {...(props.onOpenInRawLlm !== undefined ? { onOpenInRawLlm: props.onOpenInRawLlm } : {})}
      {...(props.class !== undefined ? { class: props.class } : {})}
      {...(props.enableVirtualScroll !== undefined
        ? { enableVirtualScroll: props.enableVirtualScroll }
        : {})}
      {...(props.virtualScrollThreshold !== undefined
        ? { virtualScrollThreshold: props.virtualScrollThreshold }
        : {})}
      {...(props.focusTimestampMs !== undefined
        ? { focusTimestampMs: props.focusTimestampMs }
        : {})}
      presentation={
        props.verbosity === undefined
          ? undefined
          : {
              events: presentedEvents(),
              cardIdOf: index => presentedCardIds[index],
              verbosity: props.verbosity,
            }
      }
    />
  );
}

export default ActivityTimeline;
