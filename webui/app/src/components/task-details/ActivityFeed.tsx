/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The agent activity feed of the task page and of a shared session
 * (specs/Design-System/WebUI/activity-feed-gui.md): the session's events —
 * the REST batch, then the live stream — presented by the shared
 * `ActivityFeedView` in the viewer's GUI style.
 *
 * This component owns the session's event stream: hydration of the initial
 * events, the subscription and its terminal status, the agent questions'
 * lifecycle and the activity cards the view draws for the rows it does not
 * draw itself (`renderCard`: an open question, a plan, a sub-agent's or a
 * delegation's events), the fork point (and the place of the inline fork
 * composer, `ForkSlot`), the rows of the session's answered questions
 * (feedback.md FB-20: one row per answer, authored by whoever answered it),
 * and the running session's Stop.
 * Following the bottom, Jump to latest and a seek to a moment are the
 * scroller's.
 */

import {
  Show,
  createMemo,
  createRenderEffect,
  createSignal,
  on,
  onCleanup,
  onMount,
  untrack,
  type Accessor,
  type JSX,
} from 'solid-js';
import { isServer } from 'solid-js/web';
import { isTerminalStatus } from '@agent-harbor/sse-client';

import { ActivityFeedView } from '@agent-harbor/webui-shared/components/activity-feed/ActivityFeedView';
import { StickyMessage } from '@agent-harbor/webui-shared/components/activity-feed/StickyMessage';
import { createExpansion } from '@agent-harbor/webui-shared/components/activity-feed/expansion';
import type { FeedSpacing } from '@agent-harbor/webui-shared/components/activity-feed/types';
import type { LinkedText } from '@agent-harbor/webui-shared/components/activity-feed/ActivityFeedView';
import type { LinkSpan } from '@agent-harbor/webui-shared/lib/hit-test';
import {
  CARD_ROW_TYPES,
  renderCardContent,
} from '@agent-harbor/webui-shared/components/task-details/cards/render-card';
import { BranchInsertionPoint } from '@agent-harbor/webui-shared/components/task-details/BranchInsertionPoint';
import type { OpenFileLinkHandler } from '@agent-harbor/webui-shared/components/task-details/LinkifiedText';
import {
  newestItemId,
  toFeedItems,
  type FeedItem,
} from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';
import {
  ITEMS_VERBOSITY_FOR_STYLE,
  STYLE_FOR_VERBOSITY,
} from '@agent-harbor/webui-shared/lib/activity-feed/gui-style';
import {
  DEFAULT_VERBOSITY,
  type Verbosity,
} from '@agent-harbor/webui-shared/lib/activity-presentation';
import { createStickToBottom } from '@agent-harbor/webui-shared/lib/stick-to-bottom';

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
} from '@agent-harbor/webui-shared/hooks/useActivityTimeline';
import { AgentQuestionLifecycle } from '@agent-harbor/webui-shared/components/task-details/cards/agent-question-lifecycle';
import {
  ActivityTimelineVM,
  calculateDimmedCardIds,
  type ActivityCard,
} from '@agent-harbor/webui-shared/viewmodel/activity-timeline-vm';
import { HeroCardVM } from '@agent-harbor/webui-shared/viewmodel/hero-card-vm';
import { subscribeToSession } from '../../lib/sse-manager.js';
import type { SessionEventSubscriber } from '@agent-harbor/webui-shared/lib/sse-manager';
// Import the runtime guard from the package directly (not the app's `lib/api`
// re-export) so tests that mock `lib/api` still see the real, pure guard.
import {
  isLinkSpansEvent,
  type FeedbackResponseItem,
  type LinkSpansEvent,
} from '@agent-harbor/rest-client';
import type { AgentQuestionAnswer, SessionEvent, SessionStatus } from '../../lib/api';
import { SPAN_ACTIVITY } from '@agent-harbor/webui-shared/lib/hit-test';
import { scrollBehavior, scrollIntoView } from '@agent-harbor/webui-shared/lib/motion';
import {
  forkComposerEdge,
  type ForkComposerEdge,
} from '@agent-harbor/webui-shared/lib/activity-feed/fork-composer';
import { withAnsweredQuestions } from '../../viewmodel/answered-question-vm';
import { AnsweredQuestionRow } from './AnsweredQuestionRow';

/**
 * The pending fork's place in the feed (TDP-AREQ7, FST-B-57): the element the
 * host moves its Instructions Card into, sticky on both edges of the feed's
 * scroller, and where the card stands now.
 */
export interface ForkSlot {
  /** The sticky element at the fork point (`.af-fork-slot`). */
  element: HTMLElement;
  /** Inline at the fork point, or stuck to the top or the bottom edge. */
  edge: Accessor<ForkComposerEdge>;
  /** The fork point's time, `HH:MM` (the event the fork follows). */
  at: string;
  /** Scrolls the fork point back into view (the motion helper's scroll). */
  reveal: () => void;
}

const FORK_TIME = new Intl.DateTimeFormat(undefined, {
  hour12: false,
  hour: '2-digit',
  minute: '2-digit',
});

export interface ActivityFeedProps {
  /** The agent's display name (the session's model, else its agent). */
  agentName?: string | undefined;
  /** The session's model id. */
  agentModel?: string | undefined;
  /** Session ID to subscribe to for SSE events; explicit undefined clears route ownership. */
  sessionId?: string | undefined;
  /** Authoritative REST status. Terminal sessions render without live SSE or stop actions. */
  sessionStatus?: SessionStatus;
  /** Initial REST-provided events to render before live SSE events arrive. */
  initialEvents?: SessionEvent[] | Accessor<SessionEvent[]>;
  /** Authoritative owner of the current initial-event batch. */
  initialEventsOwnerSessionId?: string | undefined | Accessor<string | undefined>;
  /** Host-provided SSE subscription bridge. */
  subscribeToSessionEvents?: SessionEventSubscriber;
  /** The running session's Stop. */
  onHeroStop?: () => void;
  /** Reports a terminal status received from the live event stream to the route owner. */
  onSessionTerminal?: (status: SessionStatus) => void;
  /** A branch insertion point was chosen. */
  onBranch?: (position: number, momentId?: string) => void;
  /**
   * The pending fork (TDP-AREQ7), owned by the host: the card it follows. The
   * feed gives the fork point after that card to the inline fork composer
   * (`onForkSlot`) and dims the rows past it; null or absent: no pending fork.
   */
  forkCardId?: string | null | undefined;
  /**
   * The pending fork's place appeared (the slot) or went (null): the host
   * moves its Instructions Card into the slot and back (FST-B-57).
   */
  onForkSlot?: (slot: ForkSlot | null) => void;
  /** A human answered an inline agent question (AQA M6). */
  onAnswerQuestion?: (requestId: string, answer: AgentQuestionAnswer) => void | Promise<void>;
  /** A detected file-path link in a card's text was clicked. */
  onOpenFileLink?: OpenFileLinkHandler;
  /** Open the LLM view at a moment (Unix ms), at an exchange when known (FST-B-12). */
  onOpenInRawLlm?: (atMs: number, exchangeId?: string) => void;
  /** Optional class name for the container. */
  class?: string;
  /** Kept for the page's props; the feed renders every row (activity-feed-gui.md FST-B-55). */
  enableVirtualScroll?: boolean;
  virtualScrollThreshold?: number;
  /** Bring the first row at or after this moment (Unix ms) to the top (TDP-AREQ7). */
  focusTimestampMs?: number | undefined;
  /** The verbosity the GUI style maps to (AFP-AREQ4, FST-B-25). */
  verbosity?: Verbosity;
  /** An event that leads the feed (the starting point). */
  leading?: JSX.Element;
  /** A follower's read-only view: no branch, stop or answer. */
  readOnly?: boolean;
  /** FST-B-52: the current GUI style's spacing; default `comfortable`. */
  spacing?: FeedSpacing;
  /** The viewer: user inputs with this id or name are "you" (FST-1). */
  self?: { id?: string; name?: string } | undefined;
  /**
   * The session's feedback requests (FB-20): each answered one leaves one row
   * in the feed, at the time of its answer, authored by its `respondedBy`
   * ("You" when that is `self`); requests in any other status draw nothing.
   */
  answeredQuestions?: readonly FeedbackResponseItem[] | Accessor<readonly FeedbackResponseItem[]>;
  /**
   * The events are a conversation's turns (`lib/conversation-events.ts`): the
   * last reply is not a completion summary (FEED-34).
   */
  conversation?: boolean;
}

function initialEventsFrom(props: ActivityFeedProps): SessionEvent[] {
  const configured = props.initialEvents;
  return typeof configured === 'function' ? configured() : (configured ?? []);
}

function initialEventsOwnerSessionIdFrom(props: ActivityFeedProps): string | undefined {
  const configured = props.initialEventsOwnerSessionId;
  return typeof configured === 'function' ? configured() : configured;
}

function eventKey(event: SessionEvent): string {
  return JSON.stringify(event);
}

export function ActivityFeed(props: ActivityFeedProps) {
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
      console.error('[ActivityFeed] SSE error:', nextError);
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
    // Recorded only: a scroll changes no row (no update of the feed's cards).
    timelineVM.recordScrollPosition(scrollTop, scrollHeight - clientHeight);
  };
  const handleFollowChange = (following: boolean) => {
    if (following) timelineVM.enableAutoFollow();
    else timelineVM.disableAutoFollow();
    setIsAutoFollowPaused(!following);
  };

  const handleBranch = (position: number, momentId?: string) => {
    // BranchInsertionPoint only reports its position. Recover the durable
    // timeline moment from the selected card so route-level branching never
    // loses the snapshot identity when the shared view invokes this adapter.
    // The host owns the pending fork and hands it back as `forkCardId`.
    const forkPosition = Math.max(0, position - 1);
    props.onBranch?.(position, momentId ?? timelineVM.cards[forkPosition]?.id);
  };

  // ---------------------------------------------------------------------------
  // The feed (activity-feed-gui.md)
  // ---------------------------------------------------------------------------

  const verbosity = () => props.verbosity ?? DEFAULT_VERBOSITY;
  const guiStyle = () => STYLE_FOR_VERBOSITY[verbosity()];
  const live = () => !sessionIsTerminal();
  // The rows: Executive builds them at Default so a turn expands in the
  // Compact form (FST-B-19).
  const eventItems = createMemo(() =>
    toFeedItems(presentedEvents(), ITEMS_VERBOSITY_FOR_STYLE[guiStyle()], {
      live: live(),
      ...(props.self ? { self: props.self } : {}),
      ...(props.conversation ? { completion: false } : {}),
    }),
  );
  const answeredRequests = (): readonly FeedbackResponseItem[] => {
    const configured = props.answeredQuestions;
    return typeof configured === 'function' ? configured() : (configured ?? []);
  };
  /** FB-20: the events' rows with one row per answered question, by the time of its answer. */
  const answered = createMemo(() =>
    withAnsweredQuestions(eventItems(), answeredRequests(), props.self ?? {}),
  );
  const items = () => answered().items;
  const source = createMemo(() => ({
    sessionId: props.sessionId ?? '',
    events: presentedEvents(),
    agentModel: props.agentModel,
  }));
  // One expansion per session and style: what the reader opened stays open
  // as events arrive.
  const expansion = createMemo(() => {
    void props.sessionId;
    void guiStyle();
    return createExpansion();
  });

  /** The cards by id, rebuilt when a card changes (not per row). */
  const cardsById = createMemo(() => {
    void updateTrigger();
    return new Map(timeline().cards.map(card => [card.id, card]));
  });
  /** The activity card an item's main event made or joined. */
  const cardOf = (item: FeedItem): ActivityCard | undefined => {
    const id = presentedCardIds[item.row.primary];
    return id === undefined ? undefined : cardsById().get(id);
  };
  const questionsResolved = () =>
    sessionIsTerminal() &&
    !['stopped', 'interrupted'].includes(streamTerminalStatus() ?? props.sessionStatus ?? '');
  /**
   * FST-B-54: the rows the feed draws as the page's cards — an agent
   * question (its choices, answer field and lifecycle: pending, submitted,
   * resolved, the chosen option), a plan, a sub-agent's or a delegation's
   * events.
   */
  const renderCard = (item: FeedItem): JSX.Element | undefined => {
    if (item.kind === 'group' || item.kind === 'hidden' || item.kind === 'summary')
      return undefined;
    const answeredRow = untrack(() => answered().rows.get(item.id));
    // The row follows its model (a viewer known only later turns it into
    // "You"): the view keeps a row whose signature did not change.
    if (answeredRow)
      return (
        <AnsweredQuestionRow
          row={answered().rows.get(item.id) ?? answeredRow}
          item={item}
          newest={newestItemId(items()) === item.id}
        />
      );
    const card = untrack(() => cardOf(item));
    if (!card) return undefined;
    if (!CARD_ROW_TYPES.has(card.type)) return undefined;
    return (
      <div class="af-page-card" data-card-type={card.type}>
        {(() => {
          // The card follows its updates (the question's lifecycle) and the
          // session's status: drawn again when either changes.
          const current = createMemo(
            () => ({ card: cardOf(item) ?? card, resolved: questionsResolved() }),
            undefined,
            { equals: (a, b) => a.card === b.card && a.resolved === b.resolved },
          );
          return (
            <Show when={current()} keyed>
              {({ card: c, resolved }) =>
                renderCardContent(
                  c,
                  isDimmedCard(c.id),
                  !props.readOnly && props.onAnswerQuestion ? handleAnswerQuestion : undefined,
                  resolved,
                )
              }
            </Show>
          );
        })()}
      </div>
    );
  };

  /**
   * An answer is delivered (AQA M6): the POST acknowledges transport only,
   * so the question shows the answer as sent; the lifecycle resolves it on
   * the agent's resume, even when the stream beats the HTTP response.
   */
  const handleAnswerQuestion = async (request: string, answer: AgentQuestionAnswer) => {
    const deliver = props.onAnswerQuestion;
    if (!deliver) throw new Error('Answer delivery is no longer available.');
    await deliver(request, answer);
    for (const card of timelineVM.cards) {
      const content = card.content as Record<string, unknown>;
      if (card.type === 'agent-question' && content['request'] === request) {
        timelineVM.updateCard({
          ...card,
          content: {
            ...content,
            submittedAnswer: answer,
            answer: content['answerConfirmed'] === true ? answer : content['answer'],
          },
        });
      }
    }
    triggerUpdate();
  };

  // M6 click-to-open: a message's or thought's detected file paths (the
  // daemon's link_spans, applied to the row's card) are links.
  const linked = (item: FeedItem): LinkedText | undefined => {
    if (item.kind !== 'message' && item.kind !== 'thought' && item.kind !== 'completed')
      return undefined;
    const card = cardOf(item);
    const content = card?.content as Record<string, unknown> | undefined;
    const spans = content?.['linkSpans'] as LinkSpan[] | undefined;
    const text = content?.['text'];
    return spans?.length && typeof text === 'string' ? { text, spans } : undefined;
  };

  // The fork point (M8, TDP-AREQ7): the host's pending fork follows a card;
  // the rows after it are dimmed and the host's composer stands where the
  // fork starts (the slot, FST-B-57). A branch insertion point sits between
  // top-level rows, at the position of the row's first card.
  const cardIndexById = createMemo(() => {
    void updateTrigger();
    return new Map(timeline().cards.map((card, index) => [card.id, index]));
  });
  const forkIndex = createMemo(() => {
    const id = props.forkCardId;
    if (!id) return null;
    return cardIndexById().get(id) ?? null;
  });
  const dimmed = createMemo(() => {
    void updateTrigger();
    return calculateDimmedCardIds(timeline().cards, forkIndex());
  });
  const isDimmedCard = (cardId: string) => dimmed().has(cardId);
  const cardPosition = (item: FeedItem): number | undefined => {
    const card = untrack(() => cardOf(item));
    if (!card) return undefined;
    const index = cardIndexById().get(card.id) ?? -1;
    return index > 0 ? index : undefined;
  };
  /**
   * Whether an answered row (FB-20), which has no card, is past the pending
   * fork: answered after the fork's card (its event's time), or at an
   * unknown time (such a row is placed last). By time, not by its place in
   * the list, so it holds for the fork card inside a group and across the
   * rebuilds that give the row a new item object.
   */
  const answeredPastFork = (id: string): boolean => {
    const fork = forkIndex();
    if (fork === null) return false;
    const card = timeline().cards[fork];
    const row = answered().rows.get(id);
    if (!card || !row) return false;
    return row.atMs === 0 || row.atMs > card.timestamp.getTime();
  };
  /**
   * The top-level row the slot stands before (kept rendered by the virtual
   * list): the first row past the fork, the next card's or an answered
   * row's, so nothing past the fork is drawn above the composer.
   */
  const forkRowId = createMemo(() => {
    const fork = forkIndex();
    if (fork === null || !props.onForkSlot) return undefined;
    return items().find(
      item =>
        cardPosition(item) === fork + 1 ||
        (answered().rows.has(item.id) && answeredPastFork(item.id)),
    )?.id;
  });
  const forkTime = () => {
    const fork = forkIndex();
    const card = fork === null ? undefined : timeline().cards[fork];
    return card ? FORK_TIME.format(card.timestamp) : '';
  };

  // The slot the host's composer moves into. One at a time: a slot that goes
  // clears only itself (the new point's slot may mount first).
  const [forkSlot, setForkSlot] = createSignal<ForkSlot | null>(null);
  createRenderEffect(on(forkSlot, slot => props.onForkSlot?.(slot), { defer: true }));
  // Lifts Jump to latest over the composer stuck to the bottom edge.
  const [jumpLift, setJumpLift] = createSignal(0);

  const ForkComposerSlot = (slotProps: { at: string }) => {
    let point: HTMLDivElement | undefined;
    let host: HTMLDivElement | undefined;
    const [edge, setEdge] = createSignal<ForkComposerEdge>('inline');
    const measure = () => {
      const element = scroller();
      if (!element || !point || !host) return;
      const view = element.getBoundingClientRect();
      if (view.height === 0) return; // not laid out (a hidden view, a test DOM)
      const card = host.getBoundingClientRect();
      const next = forkComposerEdge({
        pointTop: point.getBoundingClientRect().bottom,
        cardHeight: card.height,
        viewTop: view.top,
        viewBottom: view.bottom,
      });
      setEdge(next);
      setJumpLift(next === 'bottom' ? card.height + 8 : 0);
    };
    const slot: ForkSlot = {
      get element() {
        return host!;
      },
      edge,
      at: slotProps.at,
      reveal: () => {
        // Scrolling up to the point is the reader's move: stop following.
        stick.pause();
        setIsAutoFollowPaused(true);
        scrollIntoView(point, { block: 'center' });
      },
    };
    onMount(() => {
      const element = scroller();
      element?.addEventListener('scroll', measure, { passive: true });
      const observer =
        typeof ResizeObserver === 'undefined' ? undefined : new ResizeObserver(() => measure());
      if (host) observer?.observe(host);
      if (element) observer?.observe(element);
      measure();
      setForkSlot(slot);
      onCleanup(() => {
        element?.removeEventListener('scroll', measure);
        observer?.disconnect();
        setJumpLift(0);
        setForkSlot(current => (current === slot ? null : current));
      });
    });
    return (
      <>
        <div ref={point} class="af-fork-point" aria-hidden="true" />
        <div ref={host} class="af-fork-slot" data-testid="fork-composer-slot" data-edge={edge()} />
        <div class="af-fork-gap" aria-hidden="true" />
      </>
    );
  };

  const beforeRow = (item: FeedItem): JSX.Element => {
    if (props.readOnly || !props.onBranch) return null;
    const id = item.id;
    const isForkPoint = createMemo(() => props.onForkSlot !== undefined && forkRowId() === id);
    // An answered row is no branch point (no moment of the session stands
    // behind it), but the fork's composer stands before it when it is the
    // first row past the fork.
    if (untrack(() => answered().rows.has(id)))
      return (
        <Show when={isForkPoint()}>
          <ForkComposerSlot at={untrack(forkTime)} />
        </Show>
      );
    const position = cardPosition(item);
    if (position === undefined) return null;
    return (
      <Show
        when={isForkPoint()}
        fallback={<BranchInsertionPoint position={position} onBranch={handleBranch} />}
      >
        <ForkComposerSlot at={untrack(forkTime)} />
      </Show>
    );
  };
  const isDimmed = (item: FeedItem) => {
    // An answered row past the pending fork is dimmed with the rows there.
    if (answered().rows.has(item.id)) return answeredPastFork(item.id);
    const card = cardOf(item);
    return card !== undefined && isDimmedCard(card.id);
  };

  // Following the bottom (the operator, 2026-11-19): only the user's scroll up
  // turns it off, the very bottom turns it on (the shared createStickToBottom).
  const [scroller, setScroller] = createSignal<HTMLDivElement>();
  const stick = createStickToBottom({ onChange: handleFollowChange });
  createRenderEffect(() => {
    if (isServer) return;
    const element = scroller();
    if (element) onCleanup(stick.attach(element));
  });
  let content: HTMLDivElement | undefined;
  onMount(() => {
    if (typeof ResizeObserver === 'undefined' || !content) return;
    const observer = new ResizeObserver(() => stick.contentChanged('auto'));
    observer.observe(content);
    onCleanup(() => observer.disconnect());
  });
  createRenderEffect(
    on(
      () => presentedEvents().length,
      () => {
        if (!isServer) requestAnimationFrame(() => stick.contentChanged('auto'));
      },
      { defer: true },
    ),
  );
  const jumpToLatest = () => {
    handleJumpToLatest();
    stick.resume(scrollBehavior());
  };
  // The events that arrived since following stopped: the count on Jump to latest.
  const [eventsWhenPaused, setEventsWhenPaused] = createSignal(0);
  createRenderEffect(
    on(isAutoFollowPaused, paused => {
      if (paused) setEventsWhenPaused(untrack(presentedEvents).length);
    }),
  );
  const unseenEventCount = () =>
    isAutoFollowPaused() ? Math.max(0, presentedEvents().length - eventsWhenPaused()) : 0;
  const jumpLabel = () =>
    unseenEventCount() > 0 ? `Jump to latest (${unseenEventCount()} new)` : 'Jump to latest';

  // `?at=<ms>` and the activity strip's seek (TDP-AREQ7): the view brings the
  // first top-level row at or after the moment to the top, outlined briefly.
  // A seek stops following the bottom; no moment any more returns to where
  // the reader was (the bottom when following); the same moment again seeks
  // again.
  const [seek, setSeek] = createSignal<{ at: number } | undefined>();
  let focusedMoment: number | undefined;
  let beforeSeek: { following: boolean; scrollTop: number } | undefined;
  createRenderEffect(() => {
    if (isServer) return;
    const moment = props.focusTimestampMs;
    const count = items().length;
    const element = untrack(scroller);
    if (moment === undefined) {
      focusedMoment = undefined;
      const before = beforeSeek;
      beforeSeek = undefined;
      if (!before) return;
      if (before.following) stick.resume('auto');
      else if (element) element.scrollTop = before.scrollTop;
      return;
    }
    if (focusedMoment === moment || count === 0) return;
    focusedMoment = moment;
    beforeSeek ??= { following: stick.following(), scrollTop: element?.scrollTop ?? 0 };
    stick.pause();
    setIsAutoFollowPaused(true);
    setSeek({ at: moment });
  });

  // New rows are announced politely (the latest row's title).
  const [announcement, setAnnouncement] = createSignal('');
  createRenderEffect(
    on(
      () => items().length,
      (count, previous) => {
        if (previous === undefined || count <= previous) return;
        const latest = items()[count - 1];
        if (latest) setAnnouncement(`New activity: ${latest.title}`);
      },
    ),
  );

  const empty = () => presentedEvents().length === 0 && answered().rows.size === 0;
  const elapsed = () => {
    const seconds = Math.floor(heroElapsedMs() / 1000);
    if (seconds < 60) return `${seconds}s`;
    const minutes = Math.floor(seconds / 60);
    if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
    return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
  };

  // `isolate`: the feed is its own stacking context, so nothing inside it
  // (the branch insertion points are z-20) paints or takes the pointer over
  // what the page lays over the feed. Without it a fork point under the open
  // question strip (z-20 too, earlier in the page) won by document order and
  // showed "Fork here" inside the open question's form (TDP-AREQ7, FB-27).
  return (
    <div
      class={`relative isolate flex h-full min-w-0 flex-col overflow-hidden ${props.class ?? ''}`}
      data-testid="activity-timeline"
      style={{ '--af-jump-lift': `${jumpLift()}px` }}
      data-session-id={props.sessionId ?? ''}
      data-loading={String(isLoading())}
      data-gui-style={guiStyle()}
      data-connection-state={connectionState()}
      data-event-count={presentedEvents().length}
      data-card-count={(() => {
        void updateTrigger();
        return timeline().cards.length;
      })()}
    >
      <div
        ref={setScroller}
        class="center-column min-h-0 flex-1 overflow-y-auto bg-surface-section text-primary"
        data-testid="activity-timeline-scroll-container"
        data-activity-feed
        role="feed"
        aria-label="Agent activity"
        aria-busy={isLoading()}
        tabindex={-1}
        onScroll={event => {
          const target = event.currentTarget;
          handleScroll(target.scrollTop, target.scrollHeight, target.clientHeight);
        }}
      >
        <Show when={scroller()}>
          {element => (
            <StickyMessage
              scroller={element}
              items={items()}
              expansion={expansion}
              onJump={() => stick.pause()}
            />
          )}
        </Show>
        <div ref={content} class="flex flex-col">
          {props.leading}
          <Show
            when={!empty()}
            fallback={
              <Show when={!isLoading()}>
                <p class="px-4 py-6 text-sm text-secondary" data-testid="activity-feed-empty">
                  No activity yet.
                </p>
              </Show>
            }
          >
            <ActivityFeedView
              items={items()}
              verbosity={verbosity()}
              expansion={expansion()}
              source={source()}
              guiStyle={guiStyle()}
              spacing={props.spacing ?? 'comfortable'}
              renderCard={renderCard}
              beforeRow={beforeRow}
              isDimmed={isDimmed}
              cardIdOf={item => cardOf(item)?.id}
              scroller={scroller}
              seek={seek()}
              keepRowId={forkRowId()}
              linked={linked}
              onOpenFileLink={props.onOpenFileLink}
              onOpenInRawLlm={props.onOpenInRawLlm}
              onOpenExchange={
                props.onOpenInRawLlm
                  ? (exchangeId: string) => props.onOpenInRawLlm?.(Date.now(), exchangeId)
                  : undefined
              }
            />
          </Show>
          {/* The running session's Stop (the former hero card's), at the end of the feed. */}
          <Show when={heroCardId() !== null && heroIsRunning() && !props.readOnly}>
            <div class="af-running" data-testid="activity-running">
              <span class="af-running-dot" aria-hidden="true" />
              <span>Working · {elapsed()}</span>
              <button
                type="button"
                class="af-running-stop"
                data-testid="hero-stop-button"
                aria-label="Stop the agent"
                onClick={() => handleHeroStop()}
              >
                Stop
              </button>
            </div>
          </Show>
        </div>
      </div>
      <Show when={isLoading() && empty()}>
        <div
          class="absolute inset-0 z-10 flex items-center justify-center"
          role="status"
          aria-label="Loading activity"
          data-testid="loading-indicator"
        >
          <span class="text-sm text-secondary">Loading activity…</span>
        </div>
      </Show>
      <Show when={error()}>
        {err => (
          <div
            class="absolute right-2 top-2 z-10 rounded bg-status-error-bg px-2 py-1 text-xs text-status-error-text"
            role="status"
            data-testid="connection-status-badge"
          >
            Connection error: {err().message}
          </div>
        )}
      </Show>
      <Show when={isAutoFollowPaused() && !empty()}>
        {/* Small and in the corner (the operator, 2026-11-23: "The Jump to
            latest button is currently too long and obscrures too much of the
            content"): the arrow and the unseen count; the words are its
            tooltip and accessible name (FEED-51). */}
        <button
          type="button"
          class="af-jump"
          data-testid="jump-to-latest-button"
          title={jumpLabel()}
          aria-label={jumpLabel()}
          onClick={jumpToLatest}
        >
          <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
            <path
              d="M8 3v10M3.5 8.5 8 13l4.5-4.5"
              fill="none"
              stroke="currentColor"
              stroke-width="1.75"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
          <Show when={unseenEventCount() > 0}>
            <span class="af-jump-count" aria-hidden="true" data-testid="unseen-event-count">
              {unseenEventCount() > 99 ? '99+' : unseenEventCount()}
            </span>
          </Show>
        </button>
      </Show>
      <div
        class="sr-only"
        role="status"
        aria-live="polite"
        data-testid="activity-timeline-announcer"
      >
        {announcement()}
      </div>
    </div>
  );
}

export default ActivityFeed;
