/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feed of the real task details page, per feed style (feed-styles.md
 * FST-33/34): what the In Page stories put in `ActivityFeedOverrideContext`.
 * It receives the page's own `ActivityTimeline` props (`timeline`).
 *  - `current`: the production `ActivityTimeline` with those props,
 *    unchanged (the page as it is today).
 *  - `chat`: a scroller in the feed's place
 *    (`[data-testid=proto-feed-scroll][data-feed-proto][data-feed-style]`)
 *    with the page's `leading` card (the starting point) on top, then the
 *    style's renderer over the recording's events (the pipeline of
 *    FeedStyles.stories.tsx: `toFeedItems` over `recordedEventsWithFileEdits`).
 *    It starts at the newest entry (follow mode) and stays there while the
 *    content settles (fonts, images, late layout) until the reader scrolls
 *    up. The verbosity is the story's (the page's own control drives
 *    `current` only).
 */

import { Show, createMemo, mergeProps, onCleanup, onMount } from 'solid-js';
import { Dynamic } from 'solid-js/web';

import type { SessionEvent } from '@agent-harbor/rest-client';
import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import {
  ActivityTimeline,
  type ReadOnlyActivityTimelineProps,
} from '../../../components/task-details/ActivityTimeline';
import { ChatSticky } from './ChatSticky';
import { ITEMS_VERBOSITY_FOR_STYLE, VERBOSITY_FOR_STYLE, type GuiStyle } from './gui-style';
import { MarkVariantContext, type MarkVariant } from './marks';
import { toFeedItems } from './model';
import { RECORDINGS, type RecordingId } from './recordings';
import { FEED_STYLES, type FeedSpacing, type FeedStyleId, type TimeVariant } from './styles';
import './tokens.css';
import { createExpansion } from './useExpansion';

export interface InPageFeedProps {
  /** The page's own `ActivityTimeline` props (`leading` included). */
  timeline: ReadOnlyActivityTimelineProps;
  feedStyle: FeedStyleId;
  recording: RecordingId;
  verbosity: Verbosity;
  markVariant: MarkVariant;
  /**
   * The chat stories' GUI style (FST-B-25, the `[GUI [E]]` control): when
   * set, it decides the verbosity (gui-style.ts) instead of `verbosity`.
   */
  guiStyle?: GuiStyle | undefined;
  /** The chat style's time / avatar treatment (FST-B-36/37); undefined = `t1`. */
  timeVariant?: TimeVariant | undefined;
  /** The current GUI style's spacing (FST-B-52); undefined = `comfortable`. */
  spacing?: FeedSpacing | undefined;
}

/** How close to the bottom still counts as "at the newest entry". */
const FOLLOW_SLACK = 24;

function PrototypeFeed(props: InPageFeedProps) {
  let scroller!: HTMLDivElement;
  let content!: HTMLDivElement;
  let following = true;
  const recording = createMemo(() => RECORDINGS[props.recording]());
  const verbosity = () =>
    props.guiStyle ? VERBOSITY_FOR_STYLE[props.guiStyle] : (Number(props.verbosity) as Verbosity);
  const itemsVerbosity = () =>
    props.guiStyle ? ITEMS_VERBOSITY_FOR_STYLE[props.guiStyle] : verbosity();
  const items = createMemo(() =>
    toFeedItems(recording().events, itemsVerbosity(), recording().options),
  );
  const key = () =>
    `${props.feedStyle}|${props.recording}|${verbosity()}|${props.markVariant}|${props.guiStyle ?? ''}`;
  // A fresh expansion per rendered feed (the key); ChatSticky opens rows through it.
  const expansion = createMemo(() => {
    key();
    return createExpansion();
  });
  // Open in LLM (FST-B-12): the page's own jump (its view switch and
  // exchange selection). A synthetic exchange id may not be among the page
  // fixture's exchanges, so the call is also recorded on the scroller
  // (`data-opened-exchange`) for the captures' checks.
  const openExchange = (exchangeId: string, atMs?: number) => {
    scroller.dataset['openedExchange'] = exchangeId;
    const open = props.timeline.onOpenInRawLlm as
      | ((ms: number, exchangeId?: string) => void)
      | undefined;
    open?.(atMs ?? Date.now(), exchangeId);
  };
  const toBottom = () => {
    if (following) scroller.scrollTop = scroller.scrollHeight;
  };
  onMount(() => {
    toBottom();
    const observer = new ResizeObserver(toBottom);
    observer.observe(content);
    observer.observe(scroller);
    void document.fonts?.ready.then(toBottom);
    window.addEventListener('load', toBottom);
    onCleanup(() => {
      observer.disconnect();
      window.removeEventListener('load', toBottom);
    });
  });
  return (
    <div
      ref={scroller}
      data-testid="proto-feed-scroll"
      data-feed-proto
      data-feed-style={props.feedStyle}
      aria-label="Activity feed"
      class="min-h-0 flex-1 overflow-y-auto text-primary"
      onScroll={() => {
        following =
          scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= FOLLOW_SLACK;
      }}
      onWheel={event => {
        // A wheel up leaves follow mode at once (before the scroll settles).
        if (event.deltaY < 0) following = false;
      }}
    >
      {/* FST-B-30: the human message in effect, stuck to the top (chat only). */}
      <Show when={props.feedStyle === 'chat'}>
        <ChatSticky
          scroller={() => scroller}
          items={items()}
          expansion={expansion}
          onJump={() => (following = false)}
        />
      </Show>
      <div
        ref={content}
        class="flex flex-col"
        // Expanding an entry is the reader's own action: it leaves follow
        // mode, so the entry grows downward and nothing moves (FST-B-24)
        // instead of the view staying pinned to the bottom.
        onPointerDown={() => (following = false)}
        onKeyDown={event => {
          if (event.key === 'Enter' || event.key === ' ') following = false;
        }}
      >
        {props.timeline.leading}
        <MarkVariantContext.Provider value={props.markVariant}>
          <Show when={key()} keyed>
            {_ => {
              const rowExpansion = expansion();
              return (
                <Dynamic
                  component={FEED_STYLES[props.feedStyle].render}
                  items={items()}
                  verbosity={verbosity()}
                  expansion={rowExpansion}
                  source={recording()}
                  onOpenInRawLlm={props.timeline.onOpenInRawLlm}
                  onOpenExchange={openExchange}
                  guiStyle={props.guiStyle}
                  timeVariant={props.timeVariant}
                  spacing={props.spacing}
                />
              );
            }}
          </Show>
        </MarkVariantContext.Provider>
      </div>
    </div>
  );
}

/**
 * `current`: the production feed with the page's props. The synthetic
 * `authors-and-models` has no page of its own (its page is the feed-coverage
 * fixture's), so there the production feed reads the synthetic events
 * instead of the page's stream.
 */
function CurrentFeed(props: InPageFeedProps) {
  const synthetic = (): Partial<ReadOnlyActivityTimelineProps> => {
    if (props.recording !== 'authors-and-models') return {};
    const sessionId = props.timeline.sessionId;
    return {
      initialEvents: (RECORDINGS[props.recording]().events as SessionEvent[]).map(event => ({
        ...event,
        sessionId,
      })) as SessionEvent[],
      initialEventsOwnerSessionId: sessionId,
      subscribeToSessionEvents: () => () => {},
    };
  };
  return <ActivityTimeline {...mergeProps(props.timeline, synthetic())} />;
}

export function InPageFeed(props: InPageFeedProps) {
  return (
    <Show when={props.feedStyle !== 'current'} fallback={<CurrentFeed {...props} />}>
      <PrototypeFeed {...props} />
    </Show>
  );
}
