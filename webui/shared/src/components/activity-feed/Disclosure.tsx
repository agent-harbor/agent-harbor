/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The expansion ladder on a row (FST-24): the row attributes of the
 * renderer contract (`feedRowProps`), the disclosure button that steps the
 * ladder (`FeedDisclosure`). A style places the disclosure where it wants
 * and shows level 1's full text / output / diff / members itself
 * (`expansion.isFull` / `isExpanded` are "level ≥ 1"); the details and
 * raw levels of the abandoned document style were removed (round 4).
 */

import type { JSX } from 'solid-js';

import { format, t } from '../../l10n';
import { modelTooltip, pipelineKindOf, type FeedItem } from '../../lib/activity-feed/feed-items.js';
import type { Expansion, ExpansionLevel } from './expansion.js';

/** Whether step 1 (open) reveals anything for this item; when not, the disclosure skips it. */
export function hasOpenContent(item: FeedItem): boolean {
  return (
    item.moreLines > 0 ||
    item.children.length > 0 ||
    (item.diff?.lines?.length ?? 0) > 0 ||
    (item.command ?? '').includes('\n') ||
    // FST-B-44: a sub-agent opens to its prompt and its whole response.
    (item.subagentPrompt ?? '') !== '' ||
    item.kind === 'question' ||
    item.kind === 'anti-halting'
  );
}

/** The level the disclosure goes to next (step 1 skipped when it reveals nothing). */
export function nextLevel(item: FeedItem, level: ExpansionLevel): ExpansionLevel {
  if (level === 0) return hasOpenContent(item) ? 1 : 2;
  return ((level + 1) % 4) as ExpansionLevel;
}

/** "Expand": a row's disclosure and context menu (formatted at call time). */
export const expandLabel = () => format(t({ ctx: 'verb: open a feed row' })`Expand`);

/** "Collapse": a row's disclosure and context menu (formatted at call time). */
export const collapseLabel = () => format(t({ ctx: 'verb: close a feed row' })`Collapse`);

/** The label of the disclosure press that goes to `level`. */
function levelLabel(level: ExpansionLevel): string {
  switch (level) {
    case 0:
      return collapseLabel();
    case 1:
      return expandLabel();
    case 2:
      return format(t`Show details`);
    case 3:
      return format(t`Show raw event`);
  }
}

/** What the disclosure's next press shows (its label and tooltip). */
export function disclosureLabel(item: FeedItem, level: ExpansionLevel): string {
  return levelLabel(nextLevel(item, level));
}

/** The disclosure's accessible name on a row with a model mark: `Show details · Sonnet 4.5`. */
function labelWithModel(action: string, model: string): string {
  return format(
    t({
      comment: 'action: what the button does (Expand, Show details); model: the model name',
    })`${action} · ${model}`,
  );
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
  return { label: labelWithModel(label, friendly), title: `${label}\n${mark}` };
}

/**
 * The row attributes of the renderer contract (styles.ts): `data-feed-row`,
 * `data-row-id`, `data-row-kind`, `data-af-level`, `data-pipeline` (and,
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
    get 'data-af-level'() {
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

export interface FeedDisclosureProps {
  item: FeedItem;
  expansion: Expansion;
  class?: string;
  /** Replace the chevron (the button keeps its behaviour and attributes). */
  children?: JSX.Element;
  /**
   * Opt-in (feed, FST-B-11): the highest level the button reaches. `1`
   * toggles rest ⇄ open only (no details / raw steps); default 3 (the ladder).
   */
  maxLevel?: 1 | 3;
}

/**
 * The row's disclosure: a real button (≥ `--af-d-disclosure-size`), Enter /
 * Space step the ladder (native button), `aria-expanded`, the next step as
 * its label — plus the model's friendly name (label) and the mark's tooltip
 * (title) on a row that shows a model mark (`disclosureText`, FST-8).
 * `data-af-disclosure` is what the capture script presses.
 */
export function FeedDisclosure(props: FeedDisclosureProps) {
  const level = () => props.expansion.level(props.item.id);
  const oneLevel = () => props.maxLevel === 1;
  const next = (): ExpansionLevel =>
    oneLevel() ? (level() === 0 ? 1 : 0) : nextLevel(props.item, level());
  const text = () => {
    if (!oneLevel()) return disclosureText(props.item, level());
    const label = level() === 0 ? expandLabel() : collapseLabel();
    const mark = props.item.showMark && props.item.model ? modelTooltip(props.item) : '';
    return mark
      ? { label: labelWithModel(label, mark.split('\n')[0]!), title: `${label}\n${mark}` }
      : { label, title: label };
  };
  return (
    <button
      type="button"
      class={`af-d-disclosure${props.class ? ` ${props.class}` : ''}`}
      data-af-disclosure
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
        // The chevron points to the inline end at rest: mirrored in right to left
        // layouts. The mirror is on a wrapper so it composes after the CSS
        // rotation of the open state (still pointing down).
        <span class="inline-flex rtl:-scale-x-100">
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
        </span>
      )}
    </button>
  );
}
