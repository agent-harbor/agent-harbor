/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The page-like frame every feed style is shown and measured in (FST-15):
 * the task page's columns without its chrome. A quiet placeholder left
 * sidebar of 287 px, then the feed column and a placeholder right sidebar
 * sharing the rest equally (496 px each at 1280, 656 px at 1600), the full
 * viewport high. The feed column scrolls (`proto-feed-scroll`) and carries
 * `data-feed-proto` (the tokens' scope) and `data-feed-style`.
 */

import type { JSX } from 'solid-js';

import './tokens.css';

function Placeholder(props: { label: string; testid: string }) {
  return (
    <aside
      data-testid={props.testid}
      aria-label={props.label}
      class="flex min-h-0 items-center justify-center"
      style={{
        background: 'var(--proto-placeholder-bg)',
        color: 'var(--proto-placeholder-fg)',
      }}
    >
      <span class="text-xs tracking-wide select-none">{props.label}</span>
    </aside>
  );
}

export interface FrameProps {
  /** The style shown: `data-feed-style` on the feed column. */
  feedStyle: string;
  children: JSX.Element;
}

export function Frame(props: FrameProps) {
  return (
    <div
      data-feed-proto
      data-testid="proto-frame"
      class="grid h-screen w-full overflow-hidden bg-surface-page"
      style={{ 'grid-template-columns': '287px minmax(0, 1fr) minmax(0, 1fr)' }}
    >
      <Placeholder label="Left sidebar (placeholder)" testid="proto-left-placeholder" />
      <main
        data-testid="proto-feed-scroll"
        data-feed-proto
        data-feed-style={props.feedStyle}
        aria-label="Activity feed"
        class="flex min-h-0 min-w-0 flex-col overflow-y-auto bg-surface-page text-primary"
        style={{
          'border-left': '1px solid var(--proto-rule)',
          'border-right': '1px solid var(--proto-rule)',
        }}
      >
        {props.children}
      </main>
      <Placeholder label="Right sidebar (placeholder)" testid="proto-right-placeholder" />
    </div>
  );
}
