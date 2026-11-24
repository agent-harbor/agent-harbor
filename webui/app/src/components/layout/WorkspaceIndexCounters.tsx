/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The two counters of a workspace selector row (specs/Workspace-Index.md,
 * WSIX-AREQ1 to WSIX-AREQ3): its live issues and its outstanding AREQs, each a
 * link to the browse page's tab. A skeleton while the counts load, nothing
 * when they cannot be had. Plain links: the app's router follows them in
 * place, and a middle click opens a tab.
 */

import { Match, Switch, type JSX } from 'solid-js';

import {
  areqCounter,
  compactCount,
  issueCounter,
  workspaceIndexHref,
  type CounterText,
  type WorkspaceCountsState,
  type WorkspaceIndexTab,
} from '../../viewmodel/workspace-index-vm';

export interface WorkspaceIndexCountersProps {
  workspaceId: string;
  state: WorkspaceCountsState | undefined;
  /** Called when a counter is followed (the popup closes). */
  onOpen?: (tab: WorkspaceIndexTab) => void;
  /**
   * The breadcrumb's counters (TOP-62): the same look, without the popup's
   * column width (it aligns the rows' counters) below `lg`, so a narrow bar
   * gives the title the room.
   */
  dense?: boolean;
}

// One fixed 52 px slot per counter (glyph, then up to four digits, "1.2k"),
// left-aligned, so the popup's rows line up in columns and the loading
// skeleton holds exactly the loaded width: nothing shifts when counts arrive
// (WSI-49, WSI-53). The crumb's dense counters size to their content below `lg`.
const COUNTER_WIDTH = 'w-[3.25rem]';
const DENSE_COUNTER_WIDTH = 'lg:w-[3.25rem]';

// Plain glyph and digits on the surface they sit on (the bar, the popup row):
// no chip fill or border (operator, 2026-11-24: "Let's try to drop the black
// background on the issues and areqs counters in the top bar"); a hover fill
// and the focus ring say they are links. One look in the bar and the popup.
const COUNTER_CLASS =
  'inline-flex h-6 flex-none items-center justify-start gap-1 rounded px-1 font-mono text-[11px] ' +
  'tabular-nums text-secondary transition-colors hover:bg-surface-hover hover:text-heading ' +
  'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-primary';

function IssueGlyph(): JSX.Element {
  return (
    <svg class="h-3.5 w-3.5 flex-none" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.5" />
      <circle cx="8" cy="8" r="1.75" fill="currentColor" />
    </svg>
  );
}

function AreqGlyph(): JSX.Element {
  return (
    <svg class="h-3.5 w-3.5 flex-none" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <rect x="3" y="2" width="10" height="12" rx="1.5" stroke="currentColor" stroke-width="1.5" />
      <path
        d="M5.5 6h5M5.5 9h5M5.5 12h3"
        stroke="currentColor"
        stroke-width="1.25"
        stroke-linecap="round"
      />
    </svg>
  );
}

function Counter(props: {
  text: CounterText;
  href: string;
  testId: string;
  glyph: JSX.Element;
  dense?: boolean | undefined;
  onOpen?: () => void;
}): JSX.Element {
  return (
    <a
      href={props.href}
      class={`${COUNTER_CLASS} ${props.dense ? DENSE_COUNTER_WIDTH : COUNTER_WIDTH}`}
      aria-label={props.text.label}
      title={props.text.title}
      data-testid={props.testId}
      onClick={event => {
        // The row's own click switches the workspace; a counter only navigates.
        event.stopPropagation();
        props.onOpen?.();
      }}
    >
      {props.glyph}
      <span>{compactCount(props.text.value)}</span>
    </a>
  );
}

export function WorkspaceIndexCounters(props: WorkspaceIndexCountersProps): JSX.Element {
  // A counter's slot with a text-high pulsing bar: it reads as loading, not
  // as an empty counter, and holds the counters' width (WSIX-AREQ2). The bar
  // is the interactive border at 45%, about 1.6:1 on the popup in both themes.
  const skeletonClass = () =>
    `inline-flex h-6 flex-none items-center px-1 before:h-3 before:w-full before:animate-pulse before:rounded-full before:bg-bdr-interactive/45 before:content-[''] ${
      props.dense ? 'w-9 lg:w-[3.25rem]' : COUNTER_WIDTH
    }`;
  return (
    <Switch>
      <Match when={props.state?.kind === 'loading'}>
        <span
          class="flex flex-none items-center gap-1"
          aria-busy="true"
          aria-label="Loading counts"
          data-testid="workspace-counters-loading"
        >
          <span class={skeletonClass()} />
          <span class={skeletonClass()} />
        </span>
      </Match>
      <Match when={props.state?.kind === 'ready' && props.state}>
        {state => {
          const summary = () =>
            (state() as Extract<WorkspaceCountsState, { kind: 'ready' }>).summary;
          return (
            <span class="flex flex-none items-center gap-1" data-testid="workspace-counters">
              <Counter
                text={issueCounter(summary())}
                href={workspaceIndexHref(props.workspaceId, 'issues')}
                testId="workspace-counter-issues"
                glyph={<IssueGlyph />}
                dense={props.dense}
                onOpen={() => props.onOpen?.('issues')}
              />
              <Counter
                text={areqCounter(summary())}
                href={workspaceIndexHref(props.workspaceId, 'areqs')}
                testId="workspace-counter-areqs"
                glyph={<AreqGlyph />}
                dense={props.dense}
                onOpen={() => props.onOpen?.('areqs')}
              />
            </span>
          );
        }}
      </Match>
    </Switch>
  );
}
