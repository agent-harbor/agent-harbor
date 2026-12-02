/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The session-lifecycle feed as the WebUI follows it (OBS-M16): one
 * connection to `GET /api/v1/session-lifecycle/events`
 * (specs/REST-Service/API.md § Session Lifecycle Feed, through
 * `ApiClient.subscribeSessionLifecycle`) fanned out to every listener of the
 * page, so the left sidebar learns of a session's creation, status changes,
 * end and removal as they happen instead of re-reading `GET /api/v1/sessions`.
 *
 * - **Listeners.** A listener hears the changes in order, `resync` when it
 *   must rebuild from `GET /api/v1/sessions` (the server said so, or it joined
 *   a stream already running), and `state` when the feed goes up or down.
 *   While it is down the listener polls instead.
 * - **Resume.** The feed keeps the cursor of the last frame and reconnects
 *   with it (`?after=`), so a dropped stream replays what it missed.
 * - **Retry.** A stream that had been up for a while and dropped is reopened
 *   after {@link LIFECYCLE_RETRY.closedMs} without saying it was down; any
 *   other failure says `down` and retries with a doubling, jittered delay: from
 *   2 s to 60 s for a network failure or a refusal, from 60 s to 10 min while
 *   the server keeps no journal (501).
 * - **Hidden tabs.** The stream stays open while the tab is hidden; a drop is
 *   not retried until the tab (or, shared, any tab) is shown again, and then
 *   resumes from the cursor.
 * - **Across tabs.** Browsers allow about six HTTP/1.1 connections per origin
 *   across all tabs, and a hub reached over plain HTTP (a local daemon, a load
 *   balancer without TLS) speaks HTTP/1.1. With `crossTab`, the tabs elect one
 *   owner (`cross-tab-owner.ts`, a Web Lock), which holds the connection and
 *   relays every frame and state on a BroadcastChannel; when it closes, the
 *   next tab takes the lock and reconnects from the last relayed cursor.
 */

import type {
  SessionLifecycleEvent,
  SessionLifecycleFailure,
  SessionLifecycleHandlers,
  SessionLifecycleSubscription,
} from '@agent-harbor/rest-client';

import { electCrossTabOwner, type CrossTabChannel, type CrossTabLocks } from './cross-tab-owner';

/** What a reader of the feed hears. */
export interface LifecycleFeedListener {
  /** A change of one session, in the order the server recorded them. */
  lifecycle(event: SessionLifecycleEvent): void;
  /** Rebuild from `GET /api/v1/sessions`, then keep applying changes. */
  resync(): void;
  /** The feed is up (the reader need not poll the sessions) or down (it polls). */
  state(up: boolean): void;
}

/** Follow the feed; returns the unsubscribe. */
export type SessionLifecycleFeed = (listener: LifecycleFeedListener) => () => void;

/** Opens one connection (`ApiClient.subscribeSessionLifecycle`). */
export type LifecycleConnect = (
  handlers: SessionLifecycleHandlers,
  options: { after?: string },
) => SessionLifecycleSubscription;

/** The feed's timings (ms). */
export const LIFECYCLE_RETRY = {
  /** A stream that was up at least `steadyMs` and dropped is reopened after this. */
  closedMs: 1_000,
  steadyMs: 30_000,
  /** The first and the longest delay after a network failure or a refusal. */
  baseMs: 2_000,
  maxMs: 60_000,
  /** The first and the longest delay while the server keeps no journal (501). */
  unavailableMs: 60_000,
  unavailableMaxMs: 600_000,
  /** A connection that sends no frame (a server sends `resync` or a replay at once) is given up. */
  firstFrameMs: 15_000,
  /** How long the connection stays open after its last listener leaves (a page remounting). */
  lingerMs: 5_000,
} as const;

export interface SessionLifecycleFeedOptions {
  connect: LifecycleConnect;
  /** Share one connection among the browser's tabs; absent: this tab connects itself. */
  crossTab?: { locks: CrossTabLocks; channel: (name: string) => CrossTabChannel } | undefined;
  /** Whether this tab is hidden; default `document.visibilityState`. */
  isHidden?: () => boolean;
  /** Calls `callback` when this tab is shown or hidden; returns the unsubscribe. */
  onVisibilityChange?: (callback: () => void) => () => void;
  /** The jitter's source, in [0, 1); default `Math.random`. */
  random?: () => number;
}

/** The lock and channel name the tabs share. */
const CROSS_TAB_NAME = 'agent-harbor:session-lifecycle';

type FeedState = 'connecting' | 'up' | 'down';

/** What travels between the tabs. */
type RelayMessage =
  | { t: 'lifecycle'; event: SessionLifecycleEvent; cursor: string }
  | { t: 'resync'; cursor: string }
  | { t: 'caught_up'; cursor: string }
  | { t: 'down' }
  | { t: 'hello'; tab: string; visible: boolean }
  | { t: 'visible'; tab: string; visible: boolean }
  | { t: 'who' }
  | { t: 'bye'; tab: string };

const documentHidden = () =>
  typeof document !== 'undefined' && document.visibilityState === 'hidden';

const documentVisibility = (callback: () => void) => {
  if (typeof document === 'undefined') return () => undefined;
  document.addEventListener('visibilitychange', callback);
  return () => document.removeEventListener('visibilitychange', callback);
};

/**
 * One connection with its retry: what it hears it reports to `emit`, and it
 * reconnects only while `wanted()` (a tab that follows it is shown).
 */
function createConnection(
  options: Required<Pick<SessionLifecycleFeedOptions, 'connect' | 'random'>>,
  emit: (message: RelayMessage) => void,
  wanted: () => boolean,
) {
  let subscription: SessionLifecycleSubscription | undefined;
  let cursor: string | undefined;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  let firstFrameTimer: ReturnType<typeof setTimeout> | undefined;
  let openedAt = 0;
  let sawFrame = false;
  let failures = 0;
  let saidDown = false;
  let waitingForDemand = false;
  let stopped = true;

  const clearTimers = () => {
    if (retryTimer !== undefined) clearTimeout(retryTimer);
    if (firstFrameTimer !== undefined) clearTimeout(firstFrameTimer);
    retryTimer = firstFrameTimer = undefined;
  };

  const gotFrame = () => {
    if (firstFrameTimer !== undefined) clearTimeout(firstFrameTimer);
    firstFrameTimer = undefined;
    sawFrame = true;
    failures = 0;
    saidDown = false;
  };

  const open = () => {
    if (stopped) return;
    waitingForDemand = false;
    sawFrame = false;
    openedAt = Date.now();
    const current = options.connect(
      {
        onLifecycle: (event, id) => {
          if (subscription !== current) return;
          gotFrame();
          if (id) cursor = id;
          emit({ t: 'lifecycle', event, cursor: id });
        },
        onResync: frame => {
          if (subscription !== current) return;
          gotFrame();
          cursor = frame.cursor;
          emit({ t: 'resync', cursor: frame.cursor });
        },
        onCaughtUp: frame => {
          if (subscription !== current) return;
          gotFrame();
          cursor = frame.cursor;
          emit({ t: 'caught_up', cursor: frame.cursor });
        },
        onError: failure => {
          if (subscription !== current) return;
          subscription = undefined;
          failed(failure);
        },
      },
      cursor === undefined ? {} : { after: cursor },
    );
    subscription = current;
    firstFrameTimer = setTimeout(() => {
      firstFrameTimer = undefined;
      if (subscription !== current) return;
      subscription = undefined;
      current.close();
      failed({ kind: 'network' });
    }, LIFECYCLE_RETRY.firstFrameMs);
  };

  const failed = (failure: SessionLifecycleFailure) => {
    clearTimers();
    if (stopped) return;
    const steady =
      failure.kind === 'closed' &&
      sawFrame &&
      Date.now() - openedAt >= LIFECYCLE_RETRY.steadyMs &&
      failures === 0;
    if (steady) {
      // A long-lived stream dropped: reopen soon, from the cursor, without
      // telling the readers to poll. If that fails, they are told.
      failures = 1;
      schedule(LIFECYCLE_RETRY.closedMs);
      return;
    }
    failures++;
    if (!saidDown) {
      saidDown = true;
      emit({ t: 'down' });
    }
    const [base, max] =
      failure.kind === 'unavailable'
        ? [LIFECYCLE_RETRY.unavailableMs, LIFECYCLE_RETRY.unavailableMaxMs]
        : [LIFECYCLE_RETRY.baseMs, LIFECYCLE_RETRY.maxMs];
    const delay = Math.min(base * 2 ** (failures - 1), max);
    schedule(Math.round(delay * (0.8 + 0.4 * options.random())));
  };

  const schedule = (ms: number) => {
    retryTimer = setTimeout(() => {
      retryTimer = undefined;
      if (wanted()) open();
      else waitingForDemand = true;
    }, ms);
  };

  return {
    /** Connect, resuming after `from` when given. */
    start(from: string | undefined) {
      if (!stopped) return;
      stopped = false;
      cursor = from;
      failures = 0;
      saidDown = false;
      open();
    },
    stop() {
      stopped = true;
      clearTimers();
      const current = subscription;
      subscription = undefined;
      current?.close();
    },
    /** A follower was shown: a retry that waited for one runs now. */
    demand() {
      if (!stopped && waitingForDemand) open();
    },
  };
}

/** The feed (see the module docs). Nothing connects until the first listener. */
export function createSessionLifecycleFeed(
  options: SessionLifecycleFeedOptions,
): SessionLifecycleFeed {
  const isHidden = options.isHidden ?? documentHidden;
  const onVisibilityChange = options.onVisibilityChange ?? documentVisibility;
  const random = options.random ?? Math.random;
  const tab = `${Date.now().toString(36)}-${Math.floor(random() * 1e9).toString(36)}`;

  // The listeners and what they were told.
  const listeners = new Map<LifecycleFeedListener, { pending: boolean }>();
  let state: FeedState = 'connecting';
  let cursor: string | undefined;

  const setState = (next: FeedState) => {
    if (next === state) return;
    state = next;
    if (next === 'connecting') return;
    for (const listener of [...listeners.keys()]) listener.state(next === 'up');
  };

  /** A message from this tab's connection, or relayed from the owner's. */
  const ingest = (message: RelayMessage) => {
    switch (message.t) {
      case 'lifecycle':
        if (message.cursor) cursor = message.cursor;
        for (const listener of [...listeners.keys()]) listener.lifecycle(message.event);
        return;
      case 'resync':
        cursor = message.cursor;
        setState('up');
        for (const [listener, entry] of [...listeners]) {
          entry.pending = false;
          listener.resync();
        }
        return;
      case 'caught_up':
        cursor = message.cursor;
        setState('up');
        // Listeners that joined while it connected have nothing to apply changes to yet.
        for (const [listener, entry] of [...listeners]) {
          if (!entry.pending) continue;
          entry.pending = false;
          listener.resync();
        }
        return;
      case 'down':
        setState('down');
        // While down the readers poll; that is their rebuild.
        for (const entry of listeners.values()) entry.pending = false;
        return;
      default:
        return;
    }
  };

  // The tabs this tab relays to that are shown (only the owner keeps it).
  const visiblePeers = new Set<string>();
  const wanted = () => !isHidden() || visiblePeers.size > 0;

  let channel: CrossTabChannel | undefined;
  const post = (message: RelayMessage) => channel?.postMessage(message);
  let owning = false;

  const connection = createConnection(
    { connect: options.connect, random },
    message => {
      ingest(message);
      post(message);
    },
    wanted,
  );

  let owner: ReturnType<typeof electCrossTabOwner> | undefined;
  let stopVisibility: (() => void) | undefined;
  let lingerTimer: ReturnType<typeof setTimeout> | undefined;
  let running = false;

  const start = () => {
    running = true;
    state = 'connecting';
    stopVisibility = onVisibilityChange(() => {
      const visible = !isHidden();
      post({ t: 'visible', tab, visible });
      if (visible) connection.demand();
    });
    const crossTab = options.crossTab;
    if (!crossTab) {
      connection.start(cursor);
      return;
    }
    channel = crossTab.channel(CROSS_TAB_NAME);
    channel.onmessage = event => {
      const message = event.data as RelayMessage;
      if (!message || typeof message !== 'object') return;
      switch (message.t) {
        case 'hello':
        case 'visible':
          if (!owning) return;
          if (message.visible) visiblePeers.add(message.tab);
          else visiblePeers.delete(message.tab);
          if (message.t === 'hello') {
            // Tell the newcomer where the stream is.
            if (state === 'up' && cursor !== undefined) post({ t: 'caught_up', cursor });
            else if (state === 'down') post({ t: 'down' });
          }
          if (message.visible) connection.demand();
          return;
        case 'bye':
          visiblePeers.delete(message.tab);
          return;
        case 'who':
          if (!owning) post({ t: 'hello', tab, visible: !isHidden() });
          return;
        default:
          // The owner's own frames never come back to it on a BroadcastChannel.
          if (!owning) ingest(message);
      }
    };
    owner = electCrossTabOwner({
      name: CROSS_TAB_NAME,
      locks: crossTab.locks,
      onOwner: () => {
        owning = true;
        visiblePeers.clear();
        // Ask the others which of them are shown (they answer with hello).
        post({ t: 'who' });
        connection.start(cursor);
        return () => {
          owning = false;
          connection.stop();
        };
      },
    });
    post({ t: 'hello', tab, visible: !isHidden() });
  };

  const stop = () => {
    running = false;
    stopVisibility?.();
    stopVisibility = undefined;
    post({ t: 'bye', tab });
    owner?.stop();
    owner = undefined;
    connection.stop();
    if (channel) {
      channel.onmessage = null;
      channel.close();
      channel = undefined;
    }
    state = 'connecting';
  };

  return listener => {
    if (lingerTimer !== undefined) {
      clearTimeout(lingerTimer);
      lingerTimer = undefined;
    }
    const entry = { pending: false };
    listeners.set(listener, entry);
    if (!running) start();
    if (state === 'up') {
      listener.state(true);
      listener.resync();
    } else if (state === 'down') {
      listener.state(false);
    } else {
      entry.pending = true;
    }
    return () => {
      if (!listeners.delete(listener) || listeners.size > 0) return;
      lingerTimer = setTimeout(() => {
        lingerTimer = undefined;
        if (listeners.size === 0 && running) stop();
      }, LIFECYCLE_RETRY.lingerMs);
    };
  };
}
