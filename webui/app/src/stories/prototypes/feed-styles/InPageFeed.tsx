/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feed of the real task details page, per feed style (feed-styles.md
 * FST-33/34): what the In Page stories put in `ActivityFeedOverrideContext`.
 * It receives the page's own `ActivityTimeline` props (`timeline`).
 *  - `current`: the production `ActivityTimeline` with those props,
 *    unchanged (the page as it is today).
 *  - `chat` / `document`: a scroller in the feed's place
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
import { MarkVariantContext, type MarkVariant } from './marks';
import { toFeedItems } from './model';
import { RECORDINGS, type RecordingId } from './recordings';
import { FEED_STYLES, type FeedStyleId } from './styles';
import './tokens.css';
import { createExpansion } from './useExpansion';

export interface InPageFeedProps {
  /** The page's own `ActivityTimeline` props (`leading` included). */
  timeline: ReadOnlyActivityTimelineProps;
  feedStyle: FeedStyleId;
  recording: RecordingId;
  verbosity: Verbosity;
  markVariant: MarkVariant;
}

/** How close to the bottom still counts as "at the newest entry". */
const FOLLOW_SLACK = 24;

function PrototypeFeed(props: InPageFeedProps) {
  let scroller!: HTMLDivElement;
  let content!: HTMLDivElement;
  let following = true;
  const recording = createMemo(() => RECORDINGS[props.recording]());
  const verbosity = () => Number(props.verbosity) as Verbosity;
  const items = createMemo(() => toFeedItems(recording().events, verbosity(), recording().options));
  const key = () => `${props.feedStyle}|${props.recording}|${verbosity()}|${props.markVariant}`;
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
      <div ref={content} class="flex flex-col">
        {props.timeline.leading}
        <MarkVariantContext.Provider value={props.markVariant}>
          <Show when={key()} keyed>
            {_ => {
              const expansion = createExpansion();
              return (
                <Dynamic
                  component={FEED_STYLES[props.feedStyle].render}
                  items={items()}
                  verbosity={verbosity()}
                  expansion={expansion}
                  source={recording()}
                  onOpenInRawLlm={props.timeline.onOpenInRawLlm}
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
