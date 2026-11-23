/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The expansion ladder on a row (FST-24): the row attributes of the
 * renderer contract (`feedRowProps`), the disclosure button that steps the
 * ladder (`FeedDisclosure`), and what levels 1–3 add under a row
 * (`FeedLadder`: the pipeline's stages at 1, `DetailPanel` at 2, `RawEvent`
 * at 3). A style places the disclosure and the ladder where it wants; it
 * shows level 1's full text / output / diff / members itself
 * (`expansion.isFull` / `isExpanded` are "level ≥ 1").
 */

import { Show, type JSX } from 'solid-js';

import { DetailPanel } from './DetailPanel';
import './feed-detail.css';
import { FeedTime } from './FeedTime';
import { modelTooltip, pipelineKindOf, type FeedItem } from './model';
import { PipelineView } from './PipelineView';
import { RawEvent } from './RawEvent';
import type { Expansion, ExpansionLevel } from './useExpansion';

/** Whether step 1 (open) reveals anything for this item; when not, the disclosure skips it. */
export function hasOpenContent(item: FeedItem): boolean {
  return (
    item.moreLines > 0 ||
    item.children.length > 0 ||
    item.pipeline !== undefined ||
    (item.diff?.lines?.length ?? 0) > 0 ||
    (item.command ?? '').includes('\n') ||
    item.kind === 'question'
  );
}

/** The level the disclosure goes to next (step 1 skipped when it reveals nothing). */
export function nextLevel(item: FeedItem, level: ExpansionLevel): ExpansionLevel {
  if (level === 0) return hasOpenContent(item) ? 1 : 2;
  return ((level + 1) % 4) as ExpansionLevel;
}

const NEXT_LABEL: Record<ExpansionLevel, string> = {
  0: 'Collapse',
  1: 'Expand',
  2: 'Show details',
  3: 'Show raw event',
};

/** What the disclosure's next press shows (its label and tooltip). */
export function disclosureLabel(item: FeedItem, level: ExpansionLevel): string {
  return NEXT_LABEL[nextLevel(item, level)];
}

/**
 * FST-8 kept reachable: on a row that shows a model mark (`item.showMark`
 * with a model), the disclosure carries the mark's tooltip too, so a style
 * that swaps the mark for the disclosure on hover loses nothing. Returns
 * `{ label, title }`: the accessible name (`Show details · Sonnet 4.5`) and
 * the tooltip (`Show details`, then the mark's tooltip: friendly name and
 * raw id). `FeedDisclosure` uses it; a style drawing its own button can too.
 */
export function disclosureText(
  item: FeedItem,
  level: ExpansionLevel,
): { label: string; title: string } {
  const label = disclosureLabel(item, level);
  const mark = item.showMark && item.model ? modelTooltip(item) : '';
  if (!mark) return { label, title: label };
  const friendly = mark.split('\n')[0]!;
  return { label: `${label} · ${friendly}`, title: `${label}\n${mark}` };
}

/**
 * The row attributes of the renderer contract (styles.ts): `data-feed-row`,
 * `data-row-id`, `data-row-kind`, `data-fd-level`, `data-pipeline` (and,
 * on pipeline rows, `data-pipeline-kind` = `pipeline` | `chain`,
 * `data-pipeline-failed` when a stage failed, `data-pipeline-skipped` when
 * one was skipped), and Escape (anywhere in the row) collapsing it to 0. Spread on the row's
 * outermost element: `<div {...feedRowProps(item, expansion)}>`.
 */
export function feedRowProps(item: FeedItem, expansion: Expansion) {
  return {
    'data-feed-row': '',
    'data-row-id': item.id,
    'data-row-kind': item.kind,
    // A getter: the level stays live through a JSX spread.
    get 'data-fd-level'() {
      return expansion.level(item.id);
    },
    'data-pipeline': item.pipeline ? item.pipeline.source : undefined,
    'data-pipeline-kind': item.pipeline ? pipelineKindOf(item.pipeline) : undefined,
    'data-pipeline-failed': item.pipeline?.stages.some(stage => stage.status === 'failure')
      ? ''
      : undefined,
    'data-pipeline-skipped': item.pipeline?.stages.some(stage => stage.skipped) ? '' : undefined,
    onKeyDown: (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || expansion.level(item.id) === 0) return;
      event.stopPropagation();
      expansion.setLevel(item.id, 0);
    },
  };
}

/**
 * The neutral placement of the time and the disclosure: a 24 px slot at the
 * row's right (`.fd-row-tools`), the time before the button. The styles may
 * place `FeedTime` and `FeedDisclosure` themselves instead.
 */
export function FeedRowTools(props: {
  item: FeedItem;
  expansion: Expansion;
  newest?: boolean;
  class?: string;
}) {
  return (
    <div class={`fd-row-tools${props.class ? ` ${props.class}` : ''}`}>
      <FeedTime item={props.item} newest={props.newest ?? false} />
      <FeedDisclosure item={props.item} expansion={props.expansion} />
    </div>
  );
}

export interface FeedDisclosureProps {
  item: FeedItem;
  expansion: Expansion;
  class?: string;
  /** Replace the chevron (the button keeps its behaviour and attributes). */
  children?: JSX.Element;
  /**
   * Opt-in (chat, FST-B-11): the highest level the button reaches. `1`
   * toggles rest ⇄ open only (no details / raw steps); default 3 (the ladder).
   */
  maxLevel?: 1 | 3;
}

/**
 * The row's disclosure: a real button (≥ `--fd-disclosure-size`), Enter /
 * Space step the ladder (native button), `aria-expanded`, the next step as
 * its label — plus the model's friendly name (label) and the mark's tooltip
 * (title) on a row that shows a model mark (`disclosureText`, FST-8).
 * `data-fd-disclosure` is what the capture script presses.
 */
export function FeedDisclosure(props: FeedDisclosureProps) {
  const level = () => props.expansion.level(props.item.id);
  const oneLevel = () => props.maxLevel === 1;
  const next = (): ExpansionLevel =>
    oneLevel() ? (level() === 0 ? 1 : 0) : nextLevel(props.item, level());
  const text = () => {
    if (!oneLevel()) return disclosureText(props.item, level());
    const label = level() === 0 ? 'Expand' : 'Collapse';
    const mark = props.item.showMark && props.item.model ? modelTooltip(props.item) : '';
    return mark
      ? { label: `${label} · ${mark.split('\n')[0]!}`, title: `${label}\n${mark}` }
      : { label, title: label };
  };
  return (
    <button
      type="button"
      class={`fd-disclosure${props.class ? ` ${props.class}` : ''}`}
      data-fd-disclosure
      data-level={level()}
      aria-expanded={level() > 0}
      aria-label={text().label}
      title={text().title}
      onClick={event => {
        event.stopPropagation();
        props.expansion.setLevel(props.item.id, next());
      }}
    >
      {props.children ?? (
        <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
          <path
            d="M4.5 2.5 8 6l-3.5 3.5"
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      )}
    </button>
  );
}

export interface FeedLadderProps {
  item: FeedItem;
  expansion: Expansion;
  /** Show the pipeline's stages at level ≥ 1 (default true; a style that draws them itself passes false). */
  pipeline?: boolean;
  /** Repeat the output under the stages (default false: the row shows its own output, in full at level ≥ 1). */
  pipelineOutput?: boolean;
  onOpenInRawLlm?: ((atMs: number) => void) | undefined;
  class?: string;
}

/** What levels 1–3 add under a row: pipeline stages (1), details (2), raw events (3). */
export function FeedLadder(props: FeedLadderProps) {
  const level = () => props.expansion.level(props.item.id);
  return (
    <Show when={level() > 0}>
      <div class={props.class} data-testid="fd-ladder">
        <Show when={props.pipeline !== false && props.item.pipeline}>
          <PipelineView
            item={props.item}
            layout="stages"
            showOutput={props.pipelineOutput ?? false}
            class="mt-2"
          />
        </Show>
        <Show when={level() >= 2}>
          <DetailPanel
            item={props.item}
            expansion={props.expansion}
            onOpenInRawLlm={props.onOpenInRawLlm}
          />
        </Show>
        <Show when={level() >= 3}>
          <RawEvent events={props.item.rawEvents} />
        </Show>
      </div>
    </Show>
  );
}
