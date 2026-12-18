/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feed style `feed` — Feed (style B, activity-feed-gui.md §3, round 3).
 *
 * A conversation: humans speak in bubbles (`self` right aligned, other
 * operators left aligned with their name inline, FST-B-1), the agent
 * answers in open prose on the page (FST-B-2), and its work between two
 * messages is a quiet strip behind a 2 px guide (agent neutral, sub-agent
 * violet; FST-B-3). System rows are centred dividers (FST-B-5). The look is
 * set by activity-feed.css (type scale, surfaces, rail); this file is structure.
 *
 * Round 3 (amended by round 4, FST-B-13/27/28):
 *  - The rail (FST-B-34/36/37): no column across entries. An avatar is
 *    drawn only where the author or model changes, floated at the entry's
 *    top-right (the text wraps around it); continuation entries run to the
 *    column's edge. Times take no width: a hover chip, pinned on a run's
 *    header and the newest entry (FST-B-37).
 *    Open in LLM is in the row's context menu only.
 *  - The ladder (FST-24..26, FST-B-9): the rail's disclosure steps every
 *    row rest → open → details → raw (a click on a work line's header does
 *    the same). An open work line becomes one contained surface inside the
 *    strip; the details panel and the raw event nest inside it.
 *  - Commands and pipelines (FST-27/28, FST-B-32/33): production's one
 *    command line (`CommandLine`, webui-shared), names in status colours,
 *    `| ~1.2 KB` inlay counters; a name opens its stage panel (StagePanel.tsx).
 *
 * The renderer contract is in styles.ts.
 */

import {
  For,
  Index,
  Match,
  Show,
  Switch,
  createEffect,
  createMemo,
  createSignal,
  on,
  untrack,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';

import { CommandLine } from '../task-details/cards/CommandLine.js';
import { format, t, tn } from '../../l10n';

import { CitationChips } from '../markdown/CitationChips.js';
import { Markdown } from '../markdown/Markdown.js';
import { LinkifiedText, type OpenFileLinkHandler } from '../task-details/LinkifiedText.js';
import type { LinkSpan } from '../../lib/hit-test.js';
import { RowMenu, createToast, type RowActionsApi, type RowMenuState } from './RowMenu.js';
import {
  callFailed,
  exchangeIdOf,
  exchangeIndex,
  executiveOf,
  fromExchange,
  groupKindsOf,
  rowsFor,
  soleCallOf,
  type GuiStyle,
} from '../../lib/activity-feed/gui-styles.js';
import { CodeLines, digitsOf } from './CodeLines.js';
import { createRowVirtualizer } from '../../hooks/createRowVirtualizer.js';
import {
  FeedDisclosure,
  collapseLabel,
  expandLabel,
  feedRowProps,
  hasOpenContent,
} from './Disclosure.js';
import { FeedTime } from './FeedTime.js';
import {
  groupTitleLadder,
  type TitleCandidate,
  type TitleSegment,
} from '../../lib/activity-feed/group-title.js';
import { AuthorMark, PersonMark, authorColor } from './marks.js';
import { newestItemId, walkItems, type FeedItem } from '../../lib/activity-feed/feed-items.js';
import {
  PipelinePanel,
  createPipelinePanel,
  exitLabel,
  pipelineRecovered,
  runningLabel,
  reserveHeaderSpace,
  toDisplayStages,
} from './StagePanel.js';
import type { ActivityFeedViewProps } from './types.js';
import { shownLines, type Expansion } from './expansion.js';

interface Ctx {
  /** FST-9 in a turn: the mark on the turn's first entry and on a model change only. */
  marked: (item: FeedItem) => boolean;
  /** The first entry of an agent turn (`data-turn-start`; no weight change, FST-B-31). */
  turnStart: (item: FeedItem) => boolean;
  /**
   * FST-B-41: the agent's first marked entry after a human message — its
   * time nearly always equals the message's, so it is not pinned (hover only).
   */
  quietTime: (item: FeedItem) => boolean;
  /** Every item by id (the folded answers, FST-B-4). */
  byId: Map<string, FeedItem>;
  expansion: Expansion;
  verbosity: number;
  /** `newestItemId(items)`: the row whose time is always shown (FST-21). */
  newestId: string;
  onOpenInRawLlm?: ((atMs: number) => void) | undefined;
  /** The GUI style (FST-B-25); undefined = Compact. */
  guiStyle: GuiStyle | undefined;
  /** Detailed / Full, or verbosity ≥ 2: diffs inline at rest. */
  detailed: boolean;
  /** LLM action, context menu (FST-B-12). */
  actions: RowActionsApi;
  /** Members of an open cross-type group: one line each until opened (FST-B-18). */
  oneLine?: boolean;
  /**
   * FST-B-39a: the one call of an open group of one, drawn as its content
   * only (no line of its own: the group's line is its line).
   */
  headless?: boolean;
  /** A row the page draws as its production card (an open question, a plan…). */
  renderCard?: ((item: FeedItem) => JSX.Element | undefined) | undefined;
  /** Before a top-level row (the branch insertion points). */
  beforeRow?: ((item: FeedItem, index: number) => JSX.Element) | undefined;
  /** A row after the fork point (dimmed). */
  isDimmed?: ((item: FeedItem) => boolean) | undefined;
  /** The id of the page's activity card a row's main event made (`data-card-id`). */
  cardIdOf?: ((item: FeedItem) => string | undefined) | undefined;
  /** The text a row's file-path links index into, and the links (link_spans). */
  linked?: ((item: FeedItem) => LinkedText | undefined) | undefined;
  onOpenFileLink?: OpenFileLinkHandler | undefined;
  renderSubprocessTerminal?: ((item: FeedItem) => JSX.Element | undefined) | undefined;
  onInspectAntiHalting?: ((item: FeedItem) => void) | undefined;
}

// =============================================================================
// Classification
// =============================================================================

const WORK_KINDS = new Set([
  'tool',
  'command',
  'edit',
  'group',
  'summary',
  'thought',
  'subagent',
  'anti-halting',
  'technical',
]);

/** A row hidden by production at this level (`marker` false): not rendered. */
const invisible = (item: FeedItem) => item.kind === 'hidden' && !item.marker;

/** A centred divider (FST-B-5): hidden markers, starting point, orchestration. */
const isDivider = (item: FeedItem) =>
  item.kind === 'hidden' || (item.kind === 'other' && item.author.role === 'system');

/** A row of the work strip (FST-B-3): agent work, or any row a sub-agent wrote other than a question. */
const isStrip = (item: FeedItem) =>
  !isDivider(item) &&
  (WORK_KINDS.has(item.kind) || (item.author.role === 'subagent' && item.kind !== 'question'));

/** Who speaks: humans by identity; the agent and its sub-agents are one turn. */
function lane(item: FeedItem): string {
  if (isDivider(item)) return 'system';
  if (item.kind === 'user') return `human:${item.author.id ?? item.author.name}`;
  return 'agent';
}

/** FST-B-6 on the 4 px rhythm: 0 between strip lines, 4 inside a turn, 12 between turns. */
function gapBefore(item: FeedItem, previous: FeedItem | undefined): number {
  if (!previous) return 0;
  if (isDivider(item) || isDivider(previous)) return 8;
  if (lane(item) !== lane(previous)) return 12;
  if (isStrip(item) && isStrip(previous)) return 0;
  return 4;
}

// =============================================================================
// Formatting helpers
// =============================================================================

function formatDuration(ms: number): string {
  if (ms < 1000) return '';
  const s = ms / 1000;
  if (s < 60) {
    const seconds = s < 10 ? s.toFixed(1) : String(Math.round(s));
    return format(t({ comment: 'seconds: a duration in seconds' })`${seconds} s`);
  }
  const minutes = String(Math.floor(s / 60));
  const seconds = String(Math.round(s - Math.floor(s / 60) * 60));
  return format(
    t({
      comment: 'a duration: minutes and seconds (m and s are their unit symbols)',
    })`${minutes}m ${seconds}s`,
  );
}

/** "You": the signed-in person, as a bubble's or an answer's accessible name. */
const youLabel = () => format(t({ ctx: 'the signed-in person' })`You`);

/** "failed": a call's or command's state on its line. */
const failedLabel = () => format(t({ ctx: 'command status' })`failed`);

const join = (...parts: (string | false | undefined)[]) =>
  parts.filter((p): p is string => typeof p === 'string' && p.length > 0).join(' · ');

/** A shell call, whether the model gave it as a `command` or as a Bash / shell / exec tool. */
const SHELL_TOOL = /^(bash|shell|sh|exec|exec_command|local_shell|run_shell_command)$/i;
const isShell = (item: FeedItem) =>
  item.kind === 'command' ||
  (item.kind === 'tool' && item.command !== undefined && SHELL_TOOL.test(item.verb));

/** The `Exit code N` status line some agents prepend to the output: it goes on the header (FEED-23). */
const EXIT_LINE = /^\s*Exit code (\d+)\s*$/;

/** The exit code, from the events or else from the status line / detail the output carries. */
function exitOf(item: FeedItem): number | undefined {
  if (item.exitCode !== undefined) return item.exitCode;
  const m = EXIT_LINE.exec(item.allLines[0] ?? '') ?? /\bExit code (\d+)\b/.exec(item.detail);
  return m ? Number(m[1]) : undefined;
}

/** `146 B · 8 lines` split; `lines` dropped when the detail already says it (AFP-AREQ3b). */
function sizeParts(item: FeedItem, said = ''): { lines: string; bytes: string } {
  let lines = '';
  let bytes = '';
  for (const part of item.sizeLabel.split(' · ')) {
    if (/\blines?$/.test(part)) lines = part;
    else if (part) bytes = part;
  }
  const n = /^(\d+) line/.exec(lines)?.[1];
  if (n && new RegExp(`\\b${n} lines?\\b`).test(said)) lines = '';
  return { lines, bytes };
}

/** The detail repeats the output's first line (or the exit code the line already says). */
function detailRepeats(item: FeedItem): boolean {
  const d = item.detail.trim();
  if (!d) return true;
  const first = (item.allLines[0] ?? '').trim();
  return first.length > 0 && (first.startsWith(d) || d.startsWith(first));
}

/**
 * §6 (FST-B-10): `new` only for a file the session created — the events say
 * so (`new file mode`, a "created" result, apply_patch's `Add File`), not
 * merely a diff with no removed lines.
 */
function createdFile(item: FeedItem): boolean {
  if (item.diff?.change !== 'added') return false;
  let raw = '';
  try {
    raw = JSON.stringify(item.rawEvents);
  } catch {
    return false;
  }
  return /new file mode|\bcreated\b|\*\*\* Add File/i.test(raw);
}

/** A read tool's `cat -n` numbering (`   12→text`, `   12\ttext`): a gutter only when open (FEED-24). */
const NUMBERED = /^\s*(\d+)(?:→|\t)(.*)$/;

// =============================================================================
// Small parts
// =============================================================================

/** The mark of a row (FST-6, FST-9, FST-10) in the rail's 20 px column. */
function Mark(props: { item: FeedItem }) {
  return (
    <span class="af-mark" data-avatar>
      <Show
        when={props.item.author.role === 'self' || props.item.author.role === 'operator'}
        fallback={<AuthorMark author={props.item.author} model={props.item.model} />}
      >
        <PersonMark author={props.item.author} />
      </Show>
    </span>
  );
}

/**
 * Whether a row's rail is laid out in the flow (FST-B-34/36/37): a float at
 * the row's top-right (prose, bubbles) or the last cell of its header line
 * (work lines). Otherwise it takes no width at all (absolutely placed, its
 * time an overlay chip). In flow: a drawn avatar (the first entry of a run)
 * and the newest entry's always-shown time.
 */
function railInFlow(ctx: Ctx, item: FeedItem, marked: boolean, noTime = false): boolean {
  if (marked) return true;
  if (noTime) return false;
  return item.id === ctx.newestId;
}

/** Whether a row's time is always shown (FST-21, FST-B-37): the newest and run headers. */
function timePinned(ctx: Ctx, item: FeedItem, marked: boolean): boolean {
  if (item.id === ctx.newestId) return true;
  // FST-B-41: the first agent entry after a human message shows its time on hover only.
  return marked && !ctx.quietTime(item);
}

/**
 * The rail (FST-B-13, FST-B-34/36/37): the avatar and the time, never a
 * column across entries. The avatar is drawn only where the author or model
 * changes (`ctx.marked`), at the column's right edge; the time sits left of
 * it (run headers, the newest) or, on hover and keyboard focus, as an
 * opaque chip over the row's top-right corner. Revealing a time is an
 * opacity change only.
 */
function Rail(props: {
  item: FeedItem;
  ctx: Ctx;
  noMark?: boolean;
  /** No time here. */
  noTime?: boolean;
  /** Where the rail sits beside a prose row or a bubble (avatar on the first text line). */
  at?: 'prose' | 'bubble';
}) {
  const marked = () => props.ctx.marked(props.item) && !props.noMark;
  const pinned = () => timePinned(props.ctx, props.item, marked());
  const timed = () => !props.noTime;
  const flow = () => railInFlow(props.ctx, props.item, marked(), props.noTime);
  return (
    <div
      class="af-rail"
      data-at={props.at}
      data-marked={marked() ? '' : undefined}
      data-flow={flow() ? '' : undefined}
      // An in-flow rail whose time is not pinned (FST-B-41): the time is a hover chip, no width.
      data-time-chip={flow() && timed() && !pinned() ? '' : undefined}
    >
      <Show when={timed()}>
        <span class="af-time">
          {/* `newest` = always shown (FeedTime's contract): the newest, run headers, inline. */}
          <FeedTime item={props.item} newest={pinned()} short />
        </span>
      </Show>
      <Show when={marked()}>
        <span class="af-corner" data-avatar-slot>
          <Mark item={props.item} />
        </span>
      </Show>
    </div>
  );
}

/** Whether opening an entry reveals anything in feed (FST-B-11: one level). */
function openable(item: FeedItem): boolean {
  if (item.kind === 'user' || item.kind === 'message' || item.kind === 'completed') {
    return item.moreLines > 0;
  }
  if (item.kind === 'question') return item.question?.answered === true;
  if (item.kind === 'thought') return item.allLines.length > 1 || item.moreLines > 0;
  if (item.kind === 'technical') return item.text.length > 0;
  return hasOpenContent(item);
}

/** Output lines a work row previews at rest (FST-B-24 keeps their gutter). */
const REST_LINES = 2;

/** `openable`, plus a one-line group member's hidden output / diff (FST-B-18), or a preview cut at REST_LINES. */
function canOpen(item: FeedItem, ctx: Ctx): boolean {
  // FST-B-39a: a group of one opens when its call has something to show.
  const sole = soleCallOf(item);
  if (sole) return canOpen(sole, oneLineCtx(ctx));
  if (openable(item)) return true;
  if ((item.kind === 'tool' || item.kind === 'command') && item.allLines.length > REST_LINES) {
    return true;
  }
  return ctx.oneLine === true && (item.allLines.length > 0 || (item.diff?.lines?.length ?? 0) > 0);
}

/** A group's members: one line each until opened (FST-B-18). */
const oneLineCtx = (ctx: Ctx): Ctx => Object.create(ctx, { oneLine: { value: true } }) as Ctx;

/**
 * FST-B-39a: the context a group of one draws its call in — no line of its
 * own, and the call open exactly while the group is (the group's id stands
 * for the call's on the expansion ladder, so the call's "less" closes it).
 */
function soleCtx(ctx: Ctx, group: FeedItem, call: FeedItem): Ctx {
  const base = ctx.expansion;
  const id = (asked: string) => (asked === call.id ? group.id : asked);
  const expansion: Expansion = {
    ...base,
    level: asked => base.level(id(asked)),
    setLevel: (asked, n) => base.setLevel(id(asked), n),
    step: asked => base.step(id(asked)),
    isExpanded: asked => base.isExpanded(id(asked)),
    toggle: asked => base.toggle(id(asked)),
    isFull: asked => base.isFull(id(asked)),
    toggleFull: asked => base.toggleFull(id(asked)),
  };
  return Object.create(ctx, {
    oneLine: { value: true },
    headless: { value: true },
    expansion: { value: expansion },
  }) as Ctx;
}

/** The feed disclosure (FST-B-11, FST-B-24): rest ⇄ open, the chevron turning in place. */
function Disclosure(props: { item: FeedItem; ctx: Ctx }) {
  return (
    <Show when={canOpen(props.item, props.ctx)}>
      <FeedDisclosure
        item={props.item}
        expansion={props.ctx.expansion}
        maxLevel={1}
        class="af-disclosure"
      />
    </Show>
  );
}

/** `… +N lines`: the lines a clamped text or output hides. */
function moreLines(count: number): string {
  return format(
    tn(
      '… +{$count} line',
      '… +{$count} lines',
      { count },
      {
        comment: 'count: the number of hidden lines; a click shows them',
      },
    ),
  );
}

function MoreButton(props: { item: FeedItem; ctx: Ctx; more: number; label?: string }) {
  const full = () => props.ctx.expansion.isFull(props.item.id);
  return (
    <button
      type="button"
      class="af-more"
      aria-expanded={full()}
      onClick={event => {
        event.stopPropagation();
        props.ctx.expansion.toggleFull(props.item.id);
      }}
    >
      {full()
        ? format(t({ ctx: 'collapse a clamped text' })`less`)
        : (props.label ?? moreLines(props.more))}
    </button>
  );
}

/** The state dot (FEED-22): colour plus, on failures, the word on the line. */
function Dot(props: { item: FeedItem; error?: boolean; group?: boolean; ok?: boolean }) {
  const state = () => {
    const item = props.item;
    if (props.ok) return 'ok';
    if (item.state === 'running') return 'running';
    if (
      props.error ||
      item.state === 'failed' ||
      (item.exitCode !== undefined && item.exitCode !== 0) ||
      item.failed > 0
    )
      return 'failed';
    return props.group ? 'group' : 'ok';
  };
  return (
    <span class="af-lead" aria-hidden="true">
      <span class="af-dot" data-state={state()} />
    </span>
  );
}

function Glyph(props: { children: JSX.Element; color?: string | undefined }) {
  return (
    <span class="af-lead" aria-hidden="true" style={{ color: props.color }}>
      {props.children}
    </span>
  );
}

const Pencil = () => (
  <svg width="13" height="13" viewBox="0 0 16 16" fill="none" stroke="currentColor">
    <path
      d="M10.5 2.5 13.5 5.5 5.5 13.5H2.5V10.5Z"
      stroke-width="1.5"
      stroke-linejoin="round"
      stroke-linecap="round"
    />
  </svg>
);

const Spark = () => (
  <svg width="13" height="13" viewBox="0 0 16 16" fill="none" stroke="currentColor">
    <path
      d="M8 1.5v4M8 10.5v4M1.5 8h4M10.5 8h4M3.4 3.4l2.4 2.4M10.2 10.2l2.4 2.4M12.6 3.4l-2.4 2.4M5.8 10.2l-2.4 2.4"
      stroke-width="1.4"
      stroke-linecap="round"
    />
  </svg>
);

/** A subject truncated in the middle (FEED-65): the head shrinks, the tail stays. */
function Subject(props: {
  text: string;
  title?: string | undefined;
  mono?: boolean;
  /** Truncate in the middle (paths, commands); else at the end (lists, tasks). */
  middle?: boolean;
}) {
  const cut = () =>
    props.middle && props.text.length > 28 ? props.text.length - 14 : props.text.length;
  return (
    <span
      class="af-subject"
      classList={{ 'af-mono': props.mono === true }}
      title={props.title ?? props.text}
      // Paths and commands read left to right; other subjects take their own direction.
      dir={props.mono || props.middle ? 'ltr' : 'auto'}
    >
      {/* `white-space: pre` on both halves: a space at the cut is kept ("harbor-api -- -D"). */}
      <span class="min-w-0 overflow-hidden text-ellipsis whitespace-pre">
        {props.text.slice(0, cut())}
      </span>
      <span class="shrink-0 whitespace-pre">{props.text.slice(cut())}</span>
    </span>
  );
}

interface Part {
  text: string;
  cls?: string | undefined;
  /** The separator before this part (default ` · `). */
  sep?: string;
}

/** The right side detail: parts in priority order; what does not fit drops whole (tooltip keeps all). */
function Detail(props: { parts: (Part | false | undefined)[]; title?: string }) {
  const parts = () => props.parts.filter((p): p is Part => !!p && p.text.length > 0);
  return (
    <Show when={parts().length > 0}>
      <span
        class="af-detail"
        title={
          props.title ??
          parts()
            .map(p => p.text)
            .join(' · ')
        }
      >
        <For each={parts()}>
          {(part, i) => (
            <span class="flex min-w-0 whitespace-pre">
              <Show when={i() > 0}>
                <span class="shrink-0">{part.sep ?? ' · '}</span>
              </Show>
              <span class={`min-w-0 truncate ${part.cls ?? ''}`}>{part.text}</span>
            </span>
          )}
        </For>
      </span>
    </Show>
  );
}

/**
 * A work line's header (FST-B-3): `lead verb subject … detail | rail`.
 * A click anywhere on it steps the ladder like the rail's disclosure.
 */
function Line(props: {
  item: FeedItem;
  ctx: Ctx;
  lead: JSX.Element;
  children: JSX.Element;
  right?: JSX.Element;
  class?: string | undefined;
  /**
   * FST-B-48: the children (a width-fitted title) and the disclosure share
   * one box that takes the line's free space, so the title can measure it
   * and the chevron stays right after the title.
   */
  fit?: boolean;
}) {
  return (
    <Show when={!props.ctx.headless}>
      <div
        class={`af-line${props.class ? ` ${props.class}` : ''}`}
        onClick={event => {
          if ((event.target as HTMLElement).closest('button, a, input')) return;
          if (window.getSelection()?.toString()) return;
          const button = (event.currentTarget as HTMLElement).querySelector<HTMLButtonElement>(
            '[data-af-disclosure]',
          );
          button?.click();
        }}
      >
        {props.lead}
        <Show
          when={props.fit}
          fallback={
            <>
              {props.children}
              <Disclosure item={props.item} ctx={props.ctx} />
              <span class="af-fill" />
            </>
          }
        >
          <span class="af-fit-wrap">
            {props.children}
            <Disclosure item={props.item} ctx={props.ctx} />
          </span>
        </Show>
        {props.right}
        <Rail item={props.item} ctx={props.ctx} />
      </div>
    </Show>
  );
}

/** Output under a work line (FEED-22/24): 12.5 mono, the connector on line one, stderr marked `!`. */
function Output(props: {
  item: FeedItem;
  ctx: Ctx;
  lines?: string[];
  stderr?: boolean[];
  more?: number;
}) {
  const shown = () => shownLines(props.item, props.ctx.expansion);
  const open = () => props.ctx.expansion.isFull(props.item.id);
  const given = () => props.lines ?? shown().lines;
  /** At rest a work row previews ≤ REST_LINES lines; the rest is one "… +N lines" away. */
  const cut = () => (open() ? 0 : Math.max(0, given().length - REST_LINES));
  const lines = () => (cut() > 0 ? given().slice(0, REST_LINES) : given());
  const stderr = () => (props.stderr ?? shown().stderr).slice(0, lines().length);
  const more = () => (props.more ?? shown().more) + cut();
  const canCollapse = () => open() && props.item.allLines.length > REST_LINES;
  /**
   * FST-B-24: line numbers at rest AND open, the gutter sized for the full
   * content's last number — a read's own `cat -n` numbers, else 1..N.
   */
  const numbered = () => lines().length > 0 && lines().every(line => NUMBERED.test(line));
  const texts = () => (numbered() ? lines().map(line => NUMBERED.exec(line)![2]!) : lines());
  const firstLine = () => (numbered() ? Number(NUMBERED.exec(lines()[0]!)![1]) : 1);
  const lastNumber = () => {
    const all = props.item.allLines;
    const tail = all[all.length - 1] ?? '';
    const m = numbered() ? NUMBERED.exec(tail) : null;
    return m ? Number(m[1]) : Math.max(lines().length + more(), all.length);
  };
  const errs = () => new Set(stderr().flatMap((bad, i) => (bad ? [i] : [])));
  return (
    <Show when={lines().length > 0 && (open() || !props.ctx.oneLine)}>
      <div class="af-out">
        <CodeLines
          lines={texts()}
          firstLine={firstLine()}
          gutterDigits={digitsOf(lastNumber())}
          stderr={errs()}
          tone={open() ? 'open' : 'rest'}
          class="af-out-code"
          tail={
            more() > 0 ? <MoreButton item={props.item} ctx={props.ctx} more={more()} /> : undefined
          }
        />
        <Show when={canCollapse()}>
          <div class="af-out-more">
            <MoreButton item={props.item} ctx={props.ctx} more={0} />
          </div>
        </Show>
      </div>
    </Show>
  );
}

/** A line that starts a block of its own (markdown structure): never joined to the line before. */
const BLOCK_START =
  /^(\s{4,}|\s*([-*+]|\d+[.)])\s|\s*#{1,6}\s|\s*>|\s*\||\s*(```|~~~)|\s*([-*_])\s*\4\s*\4)/;

/**
 * The agents hard-wrap their prose at ~60–80 columns; the shared renderer
 * keeps every line break (`breaks: true`), so a narrower measure leaves
 * ragged half-lines. Feed reflows a paragraph's single line breaks into
 * spaces (CommonMark's soft breaks) — the words are unchanged; code
 * fences, lists, quotes, tables and headings keep their lines. The raw
 * text stays in the details and the raw event.
 */
function reflow(text: string): string {
  const out: string[] = [];
  let fenced = false;
  let previousJoinable = false;
  for (const line of text.split('\n')) {
    const fence = /^\s*(```|~~~)/.test(line);
    if (fence) fenced = !fenced;
    const blank = line.trim() === '';
    const joinable = !fenced && !fence && !blank && !BLOCK_START.test(line);
    if (joinable && previousJoinable && out.length > 0 && !/ {2}$|\\$/.test(out[out.length - 1]!)) {
      out[out.length - 1] = `${out[out.length - 1]!.trimEnd()} ${line.trim()}`;
    } else {
      out.push(line);
    }
    // A list item's own text can take a wrapped continuation; headings and table rows cannot.
    previousJoinable =
      !fenced &&
      !fence &&
      !blank &&
      !/^\s*(#{1,6}\s|\||>)/.test(line) &&
      (joinable || /^\s*([-*+]|\d+[.)])\s/.test(line));
  }
  return out.join('\n');
}

/** Agent / human prose (FEED-20, FEED-63): markdown at 14 / 1.55, ≤ 32 em (≤ 75 real characters). */
function Prose(props: { source: string; variant?: 'sub' | 'thought' | 'exec' }) {
  return (
    <div
      class="af-prose"
      dir="auto"
      classList={{
        'af-prose--exec': props.variant === 'exec',
        'af-prose--sub': props.variant === 'sub',
        'af-prose--thought': props.variant === 'thought',
      }}
    >
      <Markdown source={reflow(props.source)} testId="activity-prose" />
    </div>
  );
}

// =============================================================================
// Rows
// =============================================================================

interface RowProps {
  item: FeedItem;
  ctx: Ctx;
  gap: number;
  /** The previous sibling is a strip row too: the gap goes inside the guide. */
  stripPrev: boolean;
  /** Inside an open group / hidden run (its container draws the guide). */
  nested: boolean;
  /** The row's element (the virtual list measures top-level rows). */
  ref?: ((element: HTMLDivElement) => void) | undefined;
}

/** A gap between rows, plus the spacing knob's extra (FST-B-52); none stays none. */
const rowGap = (px: number) => (px > 0 ? `calc(${px}px + var(--af-row-gap, 0px))` : '0px');

function Row(props: RowProps) {
  const item = () => props.item;
  // A row the page draws as its production card (renderCard): no strip.
  const card = untrack(() => props.ctx.renderCard?.(props.item));
  const strip = () => card === undefined && isStrip(item()) && !props.nested;
  const insideGap = () => (strip() && props.stripPrev ? props.gap : 0);
  return (
    <div
      ref={element => props.ref?.(element)}
      {...feedRowProps(item(), props.ctx.expansion)}
      data-author={item().author.role}
      data-turn-start={props.ctx.turnStart(item()) ? '' : undefined}
      data-group-kinds={groupKindsOf(item())?.join(',')}
      data-executive={executiveOf(item()) ? '' : undefined}
      data-work={strip() ? '' : undefined}
      data-card={card !== undefined ? '' : undefined}
      data-dimmed={props.ctx.isDimmed?.(item()) ? '' : undefined}
      data-card-id={props.nested ? undefined : props.ctx.cardIdOf?.(item())}
      tabindex={canOpen(item(), props.ctx) ? undefined : 0}
      class="af"
      style={{
        // FST-B-52: every gap between rows grows by the spacing's `--af-row-gap`.
        'margin-top': rowGap(props.gap - insideGap()),
        '--af-author': authorColor(item().author),
      }}
      onContextMenu={event => {
        if (!props.ctx.actions.exchangeOf(item())) return;
        if ((event.target as HTMLElement).closest('[data-feed-row]') !== event.currentTarget)
          return;
        event.preventDefault();
        // A keyboard-raised menu (no pointer position) opens at the row's top right.
        if (event.clientX === 0 && event.clientY === 0) {
          const r = event.currentTarget.getBoundingClientRect();
          props.ctx.actions.openMenu(item(), r.right, r.top + 24);
        } else props.ctx.actions.openMenu(item(), event.clientX + 220, event.clientY);
      }}
      onKeyDown={event => {
        // FST-B-27 / FEED-47: the context-menu key and Shift+F10 on a focused entry.
        if (event.key !== 'ContextMenu' && !(event.key === 'F10' && event.shiftKey)) return;
        if (!props.ctx.actions.exchangeOf(item())) return;
        if ((event.target as HTMLElement).closest('[data-feed-row]') !== event.currentTarget)
          return;
        event.preventDefault();
        const r = event.currentTarget.getBoundingClientRect();
        props.ctx.actions.openMenu(item(), r.right, r.top + 24, event.target as HTMLElement);
      }}
    >
      <Show when={strip()} fallback={card ?? <RowBody item={item()} ctx={props.ctx} />}>
        <div
          class="af-strip"
          data-sub={
            item().author.role === 'subagent' && item().kind !== 'subagent' ? '' : undefined
          }
          data-sub-call={item().kind === 'subagent' ? '' : undefined}
          style={{ 'padding-top': rowGap(insideGap()) }}
        >
          <RowBody item={item()} ctx={props.ctx} />
        </div>
      </Show>
    </div>
  );
}

function RowBody(props: { item: FeedItem; ctx: Ctx }) {
  return (
    <Switch fallback={<ToolRow item={props.item} ctx={props.ctx} />}>
      <Match when={executiveOf(props.item)}>
        {turn => <ExecutiveSummary item={props.item} ctx={props.ctx} turn={turn()} />}
      </Match>
      <Match when={props.item.kind === 'user'}>
        <UserBubble item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'question'}>
        <QuestionBubble item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'message' || props.item.kind === 'completed'}>
        <MessageBlock item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'thought'}>
        <ThoughtRow item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={isShell(props.item)}>
        <CommandRow item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'edit'}>
        <EditRow item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'group' || props.item.kind === 'summary'}>
        <GroupRow item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'subagent'}>
        <SubagentRow item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'anti-halting'}>
        <AntiHaltingRow item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'hidden'}>
        <HiddenDivider item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'technical'}>
        <TechnicalLine item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'other' && props.item.author.role === 'system'}>
        <SystemDivider item={props.item} ctx={props.ctx} />
      </Match>
    </Switch>
  );
}

/**
 * FST-B-1 / FST-B-40: bubbles, right aligned, with no leading name (the
 * avatar names the author; its tooltip has the full name). The time sits
 * below the avatar, in the avatar column, so the bubble gets the width.
 */
function UserBubble(props: { item: FeedItem; ctx: Ctx }) {
  const self = () => props.item.author.role === 'self';
  const shown = () => shownLines(props.item, props.ctx.expansion);
  const source = () => (shown().more > 0 ? shown().lines.join('\n') : props.item.text);
  /**
   * FST-B-14/15: every human bubble ends at the avatar column, as wide as
   * its text needs up to the whole column; FST-B-40: no name leads it.
   */
  return (
    <div class="af-grid">
      {/* First, so that as a float (FST-B-34) the bubble sits beside it. */}
      <Rail item={props.item} ctx={props.ctx} at="bubble" />
      <div class="af-bubble-row" data-self={self() ? '' : undefined}>
        <div class="af-bubble" aria-label={self() ? youLabel() : props.item.author.name}>
          <Prose source={source()} />
          <Show when={props.item.moreLines > 0}>
            <div class="flex h-6 items-center">
              <MoreButton item={props.item} ctx={props.ctx} more={shown().more} />
            </div>
          </Show>
          <CitationChips citations={props.item.citations} links={props.item.links} />
        </div>
      </div>
    </div>
  );
}

/** FST-B-2: the agent's prose on the page, the rail floated; FEED-34: the completion says "Completed". */
/** A row's text with its detected file-path links (the daemon's link_spans). */
export interface LinkedText {
  /** The raw text the spans index into. */
  text: string;
  spans: LinkSpan[];
}

/**
 * Text with clickable file paths (M6 click-to-open): the raw text, its line
 * breaks kept, the paths as links. Markdown is not rendered here — the
 * spans index into the raw text.
 */
function LinkedProse(props: { linked: LinkedText; ctx: Ctx; variant?: 'sub' | 'thought' }) {
  return (
    <div
      class="af-prose af-linked"
      dir="auto"
      classList={{
        'af-prose--sub': props.variant === 'sub',
        'af-prose--thought': props.variant === 'thought',
      }}
      data-testid="thought-content"
    >
      <LinkifiedText
        text={props.linked.text}
        spans={props.linked.spans}
        {...(props.ctx.onOpenFileLink ? { onOpenFileLink: props.ctx.onOpenFileLink } : {})}
      />
    </div>
  );
}

/** The first line of linked text, with the links inside it. */
function firstLineOf(linked: LinkedText): LinkedText {
  const start = linked.text.search(/\S/);
  const from = Math.max(0, linked.text.lastIndexOf('\n', start) + 1);
  const end = linked.text.indexOf('\n', start);
  const to = end < 0 ? linked.text.length : end;
  return {
    text: linked.text.slice(from, to),
    spans: linked.spans
      .filter(span => span.start >= from && span.end <= to)
      .map(span => ({ ...span, start: span.start - from, end: span.end - from })),
  };
}

function MessageBlock(props: { item: FeedItem; ctx: Ctx }) {
  const linked = () => props.ctx.linked?.(props.item);
  const shown = () => shownLines(props.item, props.ctx.expansion);
  const source = () => (shown().more > 0 ? shown().lines.join('\n') : props.item.text);
  const sub = () => props.item.author.role === 'subagent';
  return (
    <div class="af-grid" classList={{ 'af-card': sub() }}>
      {/* First: a float the prose wraps around (FST-B-34). */}
      <Rail item={props.item} ctx={props.ctx} at="prose" />
      <div class="af-main">
        <Show when={props.item.kind === 'completed'}>
          <span class="af-completed">
            <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true" fill="none">
              <path
                d="M2.5 6.5 5 9l4.5-6"
                stroke="currentColor"
                stroke-width="1.7"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            {format(t({ ctx: 'the agent finished its task' })`Completed`)}
          </span>
        </Show>
        <Show
          when={linked()}
          fallback={<Prose source={source()} {...(sub() ? { variant: 'sub' as const } : {})} />}
        >
          {l => (
            <LinkedProse
              linked={l()}
              ctx={props.ctx}
              {...(sub() ? { variant: 'sub' as const } : {})}
            />
          )}
        </Show>
        <Show when={props.item.moreLines > 0 && !linked()}>
          <div class="flex h-6 items-center">
            <MoreButton item={props.item} ctx={props.ctx} more={shown().more} />
          </div>
        </Show>
        <CitationChips citations={props.item.citations} links={props.item.links} />
      </div>
    </div>
  );
}

/** `+N lines`: the lines of a thought after its first. */
function moreThoughtLines(count: number): string {
  return format(
    tn(
      '+{$count} line',
      '+{$count} lines',
      { count },
      {
        comment: "count: the number of further lines of the agent's thought",
      },
    ),
  );
}

/** FEED-21: a one-line stub; open, the whole thought in muted italic prose. */
function ThoughtRow(props: { item: FeedItem; ctx: Ctx }) {
  const linked = () => props.ctx.linked?.(props.item);
  const full = () => props.ctx.expansion.isFull(props.item.id);
  const first = () => props.item.allLines.find(line => line.trim()) ?? '';
  const multi = () => !full() && props.item.outputLines.length > 1;
  const rest = () => props.item.allLines.length - 1;
  return (
    <div class="af-card">
      <Line
        item={props.item}
        ctx={props.ctx}
        lead={
          <Glyph>
            <Spark />
          </Glyph>
        }
        right={
          <Detail
            parts={[
              {
                text: !full() && rest() > 0 ? moreThoughtLines(rest()) : '',
              },
            ]}
          />
        }
      >
        <span class="min-w-0 truncate italic" title={first()} dir="auto">
          <Show when={!full()} fallback={format(t`Thinking`)}>
            <Show when={linked()} fallback={first()}>
              {l => (
                <span data-testid="thought-content">
                  <LinkifiedText
                    text={firstLineOf(l()).text}
                    spans={firstLineOf(l()).spans}
                    {...(props.ctx.onOpenFileLink
                      ? { onOpenFileLink: props.ctx.onOpenFileLink }
                      : {})}
                  />
                </span>
              )}
            </Show>
          </Show>
        </span>
      </Line>
      <Show when={full() || multi()}>
        <div class="pb-1 ps-5">
          <Show
            when={full() && linked()}
            fallback={
              <Prose
                source={(full() ? props.item.allLines : props.item.outputLines.slice(1)).join('\n')}
                variant="thought"
              />
            }
          >
            {l => <LinkedProse linked={l()} ctx={props.ctx} variant="thought" />}
          </Show>
        </div>
      </Show>
    </div>
  );
}

/** FEED-22/27: `● Verb subject   detail`, output under the connector. */
function ToolRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const said = () => (detailRepeats(item()) ? '' : item().detail);
  const size = () => sizeParts(item(), said());
  return (
    <div class="af-card">
      <Line
        item={item()}
        ctx={props.ctx}
        lead={<Dot item={item()} />}
        right={
          <Detail
            parts={[
              item().state === 'failed' && { text: failedLabel(), cls: 'af-fail' },
              { text: said() },
              { text: size().lines },
              { text: formatDuration(item().durationMs) },
              { text: size().bytes },
            ]}
          />
        }
      >
        <span class="af-verb">{item().subject ? item().verb : item().title}</span>
        <Show when={item().subject}>
          <Subject
            text={item().subject}
            title={item().fullPath ?? item().subject}
            middle
            mono={item().fullPath !== undefined}
          />
        </Show>
      </Line>
      <Output item={item()} ctx={props.ctx} />
    </div>
  );
}

/** FEED-23: the command once (a pipeline coloured per stage), `exit N` in text, size on the line. */
function CommandRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const command = () => item().command ?? item().subject ?? item().title;
  const firstLine = () => command().split('\n')[0] ?? '';
  const multiline = () => command().includes('\n');
  const open = () => props.ctx.expansion.isFull(item().id);
  /**
   * FEED-1/23: the OVERALL result leads, at every level — `exit N` and a red
   * dot when the command failed; a chain that recovered (`… || echo`) stays
   * green and notes the failed stage in the warning tone.
   */
  const failedStage = () => item().pipeline?.stages.find(stage => stage.status === 'failure');
  const failedIndex = () => (item().pipeline?.stages.indexOf(failedStage()!) ?? -1) + 1;
  const overall = () => exitOf(item());
  const bad = () =>
    overall() !== undefined
      ? overall() !== 0
      : failedStage() !== undefined || item().state === 'failed';
  const recovered = () => !bad() && failedStage() !== undefined;
  const status = (): Part[] => {
    if (bad()) {
      const stage = failedStage();
      const exit = overall();
      const stageNumber = failedIndex();
      const code = stage?.exitCode ?? '?';
      const text =
        exit !== undefined
          ? exitLabel(exit)
          : stage
            ? format(
                t({
                  comment: 'stageNumber: the failed stage (1, 2, …); code: its exit status',
                })`stage ${stageNumber}: exit ${code}`,
              )
            : failedLabel();
      return [{ text, cls: 'af-fail' }];
    }
    if (recovered()) {
      const stageNumber = failedIndex();
      const text = format(
        t({
          comment:
            'the command succeeded although a stage failed; stageNumber: that stage (1, 2, …)',
        })`ok · stage ${stageNumber} failed`,
      );
      return [{ text, cls: 'af-warn' }];
    }
    return [];
  };
  /** The size, minus the `Exit code N` lines the output no longer shows. */
  const size = () => {
    const removed = item().allLines.filter(line => EXIT_LINE.test(line)).length;
    if (!removed) return sizeParts(item());
    const n = item().allLines.length - removed;
    const count = n;
    return {
      lines:
        count > 0
          ? format(
              tn(
                '{$count} line',
                '{$count} lines',
                { count },
                {
                  comment: 'count: the number of lines of output',
                },
              ),
            )
          : '',
      bytes: '',
    };
  };
  /** The output without the `Exit code N` status line (it is on the header). */
  const output = () => {
    const shown = shownLines(item(), props.ctx.expansion);
    const keep = shown.lines.map(line => !EXIT_LINE.test(line));
    return {
      lines: shown.lines.filter((_, i) => keep[i]),
      stderr: shown.stderr.filter((_, i) => keep[i]),
      more: shown.more,
    };
  };
  const noOutputDetail = () =>
    output().lines.length === 0 && item().detail && !/exit code/i.test(item().detail)
      ? item().detail
      : '';
  /** FST-B-29 (PIPE): a pipeline is production's line (multi-line as written); a stage panel under it. */
  const pipeLine = () => item().pipeline !== undefined;
  const pipePanel = createPipelinePanel();
  const pipeStages = createMemo(() => (item().pipeline ? toDisplayStages(item().pipeline!) : []));
  const pipeRunning = () =>
    item().state === 'running' || pipeStages().some(stage => stage.status === 'running');
  /** FEED-1's one cue after the line: nothing on success, `exit N` on failure, `running`. */
  const pipeCue = (): { text: string; tone: 'fail' | 'running' } | null => {
    if (pipeRunning()) return { text: runningLabel(), tone: 'running' };
    const exit = item().exitCode;
    return exit !== undefined && exit !== 0 ? { text: exitLabel(exit), tone: 'fail' } : null;
  };
  return (
    <div class="af-card">
      <Line
        item={item()}
        ctx={props.ctx}
        class={pipeLine() ? 'af-pipe-head' : undefined}
        lead={
          // PIPE: a chain that exited 0 after a failed stage is `recovered` (amber), not ok.
          pipeLine() && pipelineRecovered(item()) ? (
            <span class="af-lead" aria-hidden="true">
              <span class="af-dot" data-state="recovered" />
            </span>
          ) : (
            <Dot item={item()} error={bad()} ok={!bad() && item().state !== 'running'} />
          )
        }
        right={
          <Detail
            parts={
              // PIPE (FST-B-29): a pipeline says its result on the line, as production; no meta here.
              pipeLine()
                ? []
                : [
                    ...status(),
                    { text: size().lines },
                    { text: size().bytes },
                    { text: formatDuration(item().durationMs) },
                  ]
            }
          />
        }
      >
        <span class="af-verb af-mono">$</span>
        <Show
          when={pipeLine()}
          fallback={
            // A plain command in the pipeline line's grammar (highlighted, its
            // name in the status colour), cut with an ellipsis at the end.
            <span class="af-subject af-shell" title={command()} dir="ltr">
              <CommandLine
                command={multiline() && !open() ? `${firstLine()} …` : firstLine()}
                status={item().state === 'running' ? 'running' : bad() ? 'failure' : 'success'}
                variant="inline"
                prompt={false}
                class="af-pipe-oneline"
              />
            </span>
          }
        >
          <div class="af-pipe" ref={reserveHeaderSpace} data-pipeline-line="" dir="ltr">
            <CommandLine
              command={
                item().command ??
                pipeStages()
                  .map(s => s.command)
                  .join(' | ')
              }
              pipelineStages={pipeStages()}
              {...(item().exitCode !== undefined ? { exitCode: item().exitCode! } : {})}
              isRunning={pipeRunning()}
              onStop={() => {}}
              variant="inline"
              prompt={false}
              expandedStage={pipePanel.panel()?.index ?? null}
              onCommandClick={i => pipePanel.toggle(i)}
              trailing={
                <Show when={pipeCue()}>
                  {c => (
                    <span class="af-pipe-cue" data-tone={c().tone}>
                      {c().text}
                    </span>
                  )}
                </Show>
              }
            />
          </div>
        </Show>
      </Line>
      <Show when={pipeLine()}>
        <PipelinePanel item={item()} panel={pipePanel} />
      </Show>
      <Show when={multiline() && open() && !pipeLine()}>
        <pre
          class="af-mono ps-5 whitespace-pre-wrap text-primary"
          dir="ltr"
          style={{ 'line-height': '18px', 'overflow-wrap': 'anywhere' }}
        >
          {command().split('\n').slice(1).join('\n')}
        </pre>
      </Show>
      {/* PIPE: a stage panel replaces the entry's output preview while open. */}
      <Show when={!(pipeLine() && pipePanel.panel())}>
        <Show
          when={output().lines.length > 0}
          fallback={
            <Show when={noOutputDetail()}>
              <Output
                item={item()}
                ctx={props.ctx}
                lines={[noOutputDetail()]}
                stderr={[false]}
                more={0}
              />
            </Show>
          }
        >
          <Output
            item={item()}
            ctx={props.ctx}
            lines={output().lines}
            stderr={output().stderr}
            more={output().more}
          />
        </Show>
      </Show>
    </div>
  );
}

/** FEED-26: `✎ path  +A −D` one line; Detailed adds the diff ≤ 12 lines, open shows it whole. */
function EditRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const diff = () => item().diff;
  const open = () => props.ctx.expansion.isFull(item().id);
  const lines = () => diff()?.lines ?? [];
  const showDiff = () =>
    (open() || (props.ctx.detailed && !props.ctx.oneLine)) && lines().length > 0;
  const shown = () => (open() ? lines() : lines().slice(0, 12));
  const more = () => lines().length - shown().length;
  return (
    <div class="af-card">
      <Line
        item={item()}
        ctx={props.ctx}
        lead={
          <Glyph color={item().state === 'failed' ? 'var(--status-error)' : undefined}>
            <Pencil />
          </Glyph>
        }
        right={
          <Detail
            parts={
              diff()
                ? [
                    createdFile(item()) && {
                      text: format(t({ ctx: 'a file the session created' })`new`),
                    },
                    { text: `+${diff()!.added}`, cls: 'af-add' },
                    diff()!.change !== 'added' && {
                      text: `−${diff()!.removed}`,
                      cls: 'af-del',
                      sep: ' ',
                    },
                  ]
                : [{ text: item().detail }]
            }
          />
        }
      >
        <span class="af-verb">{item().verb || format(t({ ctx: 'verb: a file edit' })`Edit`)}</span>
        <Subject
          text={diff()?.path ?? item().subject}
          title={item().fullPath ?? item().subject}
          middle
          mono
        />
      </Line>
      <Show when={showDiff()}>
        <div class="af-out af-diff-out">
          <CodeLines
            lines={shown().map(line => line.text)}
            signs={shown().map(line => line.type)}
            gutterDigits={digitsOf(lines().length)}
            tone={open() ? 'open' : 'rest'}
            class="af-out-code af-diff"
          />
          <Show when={more() > 0}>
            <div class="af-out-more">
              <MoreButton item={item()} ctx={props.ctx} more={more()} />
            </div>
          </Show>
        </div>
      </Show>
    </div>
  );
}

/** One call's full command line in a group title: production's CommandLine (FST-B-32), one line. */
function TitleCommand(props: { item: FeedItem; text: string }) {
  const item = () => props.item;
  const running = () => item().state === 'running';
  const status = () => (running() ? 'running' : callFailed(item()) ? 'failure' : 'success');
  return (
    <span class="af-fit-cmd" data-title-command>
      <Show
        when={item().pipeline}
        fallback={
          <CommandLine command={props.text} status={status()} variant="inline" prompt={false} />
        }
      >
        {pipeline => (
          <CommandLine
            command={props.text}
            pipelineStages={toDisplayStages(pipeline())}
            {...(item().exitCode !== undefined ? { exitCode: item().exitCode! } : {})}
            isRunning={running()}
            onStop={() => {}}
            variant="inline"
            prompt={false}
          />
        )}
      </Show>
    </span>
  );
}

/** A title candidate: its segments, the first verb capitalized, parts joined by `, `. */
function TitleView(props: { segments: TitleSegment[] }) {
  return (
    <Index each={props.segments}>
      {(segment, i) => (
        <>
          {i > 0 ? ', ' : ''}
          <span class="af-fit-verb">
            {i === 0
              ? segment().verb.charAt(0).toUpperCase() + segment().verb.slice(1)
              : segment().verb}
          </span>{' '}
          <Index each={segment().parts}>
            {(part, k) => (
              <>
                {k > 0 ? ', ' : ''}
                <Show
                  when={part().command}
                  fallback={<span class="af-fit-name">{part().text}</span>}
                >
                  {command => <TitleCommand item={command()} text={part().text} />}
                </Show>
              </>
            )}
          </Index>
        </>
      )}
    </Index>
  );
}

/** The document's fonts loaded (read once: `document.fonts.ready` is costly per call). */
let fontsPromise: Promise<unknown> | undefined;
const fontsLoaded = () =>
  (fontsPromise ??=
    typeof document !== 'undefined' && document.fonts ? document.fonts.ready : Promise.resolve());

/**
 * Title measurements queued for the next frame: every read first (one
 * layout), then every write — a scroll of the virtual list mounts a few
 * group rows at once.
 */
let measureQueue: (() => () => void)[] = [];
function measureSoon(read: () => () => void) {
  if (typeof requestAnimationFrame !== 'function') return read()();
  measureQueue.push(read);
  if (measureQueue.length > 1) return;
  requestAnimationFrame(() => {
    const queued = measureQueue;
    measureQueue = [];
    const writes = queued.map(job => job());
    for (const write of writes) write();
  });
}

/**
 * FST-B-48: the group row's title, the most detailed candidate of the ladder
 * that fits the line. Each candidate's natural width is measured once (an
 * invisible, inert copy; again when the fonts load or the candidates
 * change); a ResizeObserver on the line's free box only reads its width, so
 * a resize picks another candidate without a reflow loop. Only the last
 * candidate is cut, with an ellipsis.
 */
function FitTitle(props: { candidates: TitleCandidate[] }) {
  let measure: HTMLSpanElement | undefined;
  let host: HTMLSpanElement | undefined;
  const [widths, setWidths] = createSignal<number[]>([]);
  const [room, setRoom] = createSignal(Number.POSITIVE_INFINITY);
  const remeasure = (): (() => void) => {
    if (!measure) return () => {};
    const measured = [...measure.children].map(child =>
      Math.ceil((child as HTMLElement).getBoundingClientRect().width),
    );
    return () => setWidths(measured);
  };
  onMount(() => {
    // Measured with every title that mounted this frame, in one pass of reads
    // (a scroll of the virtual list mounts a few rows at once).
    measureSoon(remeasure);
    void fontsLoaded().then(() => measureSoon(remeasure));
    const box = host?.parentElement;
    if (!box || typeof ResizeObserver === 'undefined') return;
    const disclosure = () => box.querySelector<HTMLElement>(':scope > .af-disclosure');
    const observer = new ResizeObserver(entries => {
      const width = entries[entries.length - 1]!.contentRect.width;
      setRoom(Math.max(0, width - (disclosure()?.offsetWidth ?? 0)));
    });
    observer.observe(box);
    onCleanup(() => observer.disconnect());
  });
  const chosen = createMemo(() => {
    const all = props.candidates;
    const w = widths();
    // Not measured yet (the first frame, the server): the most detailed, cut at the edge.
    if (w.length !== all.length) return 0;
    const i = w.findIndex(width => width <= room());
    return i < 0 ? all.length - 1 : i;
  });
  return (
    <span
      ref={host}
      class="af-fit"
      data-group-title
      data-title-level={chosen()}
      title={props.candidates[0]?.text}
    >
      <span class="af-fit-shown">
        <TitleView segments={props.candidates[chosen()]?.segments ?? []} />
      </span>
      <span ref={measure} class="af-fit-measure" aria-hidden="true" inert>
        <For each={props.candidates}>
          {candidate => (
            <span class="af-fit-candidate">
              <TitleView segments={candidate.segments} />
            </span>
          )}
        </For>
      </span>
    </span>
  );
}

/** `N failed`: the calls of a group that failed. */
function failedCount(count: number): string {
  return format(
    tn(
      '{$count} failed',
      '{$count} failed',
      { count },
      {
        comment: 'count: the number of calls in the group that failed',
      },
    ),
  );
}

/**
 * FEED-28 / AFP-AREQ3-4: one line; open, its members behind a hairline
 * guide — or, for a group of one call (FST-B-39a), that call's own content.
 */
function GroupRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const open = () => props.ctx.expansion.isExpanded(item().id);
  const sole = () => soleCallOf(item());
  /** FST-B-48: a Compact run's title ladder (none for production's groups). */
  const ladder = createMemo(() =>
    groupKindsOf(item()) !== undefined ? groupTitleLadder(item().children) : [],
  );
  return (
    <div class="af-card">
      <Line
        item={item()}
        ctx={props.ctx}
        fit={ladder().length > 0}
        lead={<Dot item={item()} group />}
        right={
          <Detail
            parts={[
              item().failed > 0 && { text: failedCount(item().failed), cls: 'af-fail' },
              { text: formatDuration(item().durationMs) },
            ]}
          />
        }
      >
        <Show
          when={ladder().length > 0}
          fallback={
            <>
              <span class="af-verb">{item().verb}</span>
              <Show when={item().subject}>
                <Subject
                  text={item().subject.replace(/\s*·\s*\d+ failed\b/, '')}
                  title={item().subject}
                />
              </Show>
            </>
          }
        >
          <FitTitle candidates={ladder()} />
        </Show>
      </Line>
      <Show when={open()}>
        <Show
          when={sole()}
          fallback={
            <div class="af-members">
              <RowList
                items={item().children}
                ctx={groupKindsOf(item()) ? oneLineCtx(props.ctx) : props.ctx}
                nested
              />
            </div>
          }
        >
          {call => <RowBody item={call()} ctx={soleCtx(props.ctx, item(), call())} />}
        </Show>
      </Show>
    </div>
  );
}

/** `Done (3 tool uses · 1.8k tokens · 4s)` as parts: state, tool uses, duration, then tokens. */
function subagentParts(detail: string, cls: string | undefined): Part[] {
  const m = /^([^(]*?)\s*\((.*)\)\s*$/.exec(detail);
  if (!m) return [{ text: detail, cls }];
  const inner = m[2]!.split(' · ').filter(Boolean);
  const isDuration = (p: string) => /^\d+(\.\d+)?\s*(ms|s|m)$|^\d+m \d+s$/.test(p);
  const isTokens = (p: string) => /\btokens?$/.test(p);
  const order = [
    ...inner.filter(p => !isDuration(p) && !isTokens(p)),
    ...inner.filter(isDuration),
    ...inner.filter(isTokens),
  ];
  return [{ text: m[1]!, cls }, ...order.map(text => ({ text }))];
}

/** `Show N steps`: opens a sub-agent's steps. */
function showSteps(count: number): string {
  return format(
    tn(
      'Show {$count} step',
      'Show {$count} steps',
      { count },
      {
        comment: 'count: the number of steps the sub-agent took',
      },
    ),
  );
}

/**
 * FEED-31: the sub-agent's call, its state and its report, in its own violet
 * strip; open (FST-B-44), its prompt and its whole response, then its steps.
 */
function SubagentRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const name = () => item().author.name;
  const task = () => item().subagentName ?? item().subject;
  const failed = () => item().state === 'failed';
  const open = () => props.ctx.expansion.isExpanded(item().id);
  return (
    <div class="af-card">
      <Line
        item={item()}
        ctx={props.ctx}
        lead={<Dot item={item()} />}
        right={
          <Detail
            title={item().detail}
            parts={subagentParts(item().detail, failed() ? 'af-fail' : undefined)}
          />
        }
      >
        <span class="af-verb" style={{ color: 'var(--af-author)' }}>
          {name()}
        </span>
        <Show when={task() && task() !== name()}>
          <Subject text={task()} />
        </Show>
      </Line>
      {/*
        FST-B-44: open, the prompt the sub-agent was started with and its
        whole response, as markdown, each under its label (then its steps).
      */}
      <Show when={open() && item().subagentPrompt}>
        <div class="af-sub-io ps-5" data-subagent-io>
          <div class="af-sub-label">{format(t({ ctx: 'what a sub-agent was asked' })`Prompt`)}</div>
          <div data-subagent-prompt>
            <Prose source={item().subagentPrompt!} variant="sub" />
          </div>
          <div class="af-sub-label">
            {format(t({ ctx: 'what a sub-agent answered' })`Response`)}
          </div>
          <div data-subagent-response>
            <Show
              when={item().text.trim()}
              fallback={
                <span class="text-[13px] text-secondary italic">
                  {item().state === 'running' ? format(t`Still working…`) : format(t`No response`)}
                </span>
              }
            >
              <Prose source={item().text} variant="sub" />
            </Show>
          </div>
        </div>
      </Show>
      <Show when={item().outputLines.length > 0 && !(open() && item().subagentPrompt)}>
        <div class="ps-5">
          <Prose source={shownLines(item(), props.ctx.expansion).lines.join('\n')} variant="sub" />
          <Show when={item().moreLines > 0 && !open()}>
            <div class="flex h-6 items-center">
              <MoreButton
                item={item()}
                ctx={props.ctx}
                more={shownLines(item(), props.ctx.expansion).more}
              />
            </div>
          </Show>
        </div>
      </Show>
      <Show when={item().children.length > 0}>
        <div class="ps-5">
          <Show
            when={open()}
            fallback={
              <button
                type="button"
                class="af-more ms-0"
                aria-expanded="false"
                onClick={() => props.ctx.expansion.toggle(item().id)}
              >
                {showSteps(item().children.length)}
              </button>
            }
          >
            <div class="af-members af-sub-steps">
              <RowList items={item().children} ctx={props.ctx} nested />
            </div>
          </Show>
        </div>
      </Show>
    </div>
  );
}

function antiHaltingBadgeLabel(
  kind: string,
  classification: string,
  ptyAttachable: boolean,
): string {
  if (ptyAttachable || kind === 'interactive_backgrounded' || kind === 'command_handed_to_person') {
    return format(t({ ctx: 'anti-halting event badge' })`Interactive PTY`);
  }
  if (kind === 'command_returned')
    return format(t({ ctx: 'anti-halting event badge' })`PTY returned`);
  if (kind === 'timeout_extended' || classification === 'legitimate_progress') {
    return format(t({ ctx: 'anti-halting event badge' })`Timeout extended`);
  }
  if (kind === 'resume_confirmed') return format(t({ ctx: 'anti-halting event badge' })`Resumed`);
  if (kind === 'process_terminated')
    return format(t({ ctx: 'anti-halting event badge' })`Terminated`);
  if (kind === 'loop_detected')
    return format(t({ ctx: 'anti-halting event badge' })`Loop detected`);
  if (kind === 'loop_cleared' || kind === 'stall_cleared') {
    return format(t({ ctx: 'anti-halting event badge' })`Cleared`);
  }
  if (kind === 'stall_detected')
    return format(t({ ctx: 'anti-halting event badge' })`Thinking stall`);
  if (kind === 'output_truncated')
    return format(t({ ctx: 'anti-halting event badge' })`Output capped`);
  if (kind === 'feedback_generated')
    return format(t({ ctx: 'anti-halting event badge' })`Feedback`);
  if (kind === 'diagnostic_started')
    return format(t({ ctx: 'anti-halting event badge' })`Diagnosing`);
  if (classification === 'deadlock')
    return format(t({ ctx: 'anti-halting event badge' })`Deadlock`);
  if (classification === 'busy_loop')
    return format(t({ ctx: 'anti-halting event badge' })`Busy loop`);
  if (classification === 'network')
    return format(t({ ctx: 'anti-halting event badge' })`Network wait`);
  if (classification === 'waiting_for_event') {
    return format(t({ ctx: 'anti-halting event badge' })`Waiting`);
  }
  if (classification === 'interactive') {
    return format(t({ ctx: 'anti-halting event badge' })`Interactive`);
  }
  return format(t({ ctx: 'anti-halting event badge' })`Anti-Halt`);
}

function antiHaltingClassificationLabel(classification: string): string {
  switch (classification) {
    case 'interactive':
      return format(t({ ctx: 'anti-halting classification' })`Interactive prompt`);
    case 'deadlock':
      return format(t({ ctx: 'anti-halting classification' })`Deadlock / contention`);
    case 'waiting_for_event':
      return format(t({ ctx: 'anti-halting classification' })`Waiting for event`);
    case 'busy_loop':
      return format(t({ ctx: 'anti-halting classification' })`Busy loop`);
    case 'network':
      return format(t({ ctx: 'anti-halting classification' })`Network wait`);
    case 'file_io':
      return format(t({ ctx: 'anti-halting classification' })`File I/O wait`);
    case 'resource_wait':
      return format(t({ ctx: 'anti-halting classification' })`Resource wait`);
    case 'legitimate_progress':
      return format(t({ ctx: 'anti-halting classification' })`Legitimate progress`);
    case 'command_loop':
      return format(t({ ctx: 'anti-halting classification' })`Command loop`);
    case 'analysis_paralysis':
      return format(t({ ctx: 'anti-halting classification' })`Analysis paralysis`);
    default:
      return classification || format(t({ ctx: 'anti-halting classification' })`Unknown`);
  }
}

function antiHaltingActionLabel(action: string): string {
  switch (action) {
    case 'backgrounded_interactive_pty':
    case 'interactive_backgrounded':
      return format(t({ ctx: 'anti-halting recovery action' })`Backgrounded to interactive PTY`);
    case 'timeout_extended':
      return format(t({ ctx: 'anti-halting recovery action' })`Extended timeout`);
    case 'process_terminated':
      return format(t({ ctx: 'anti-halting recovery action' })`Terminated process`);
    case 'feedback_injected':
      return format(t({ ctx: 'anti-halting recovery action' })`Injected agent feedback`);
    case 'notified_monitor':
      return format(t({ ctx: 'anti-halting recovery action' })`Notified agent monitor`);
    case 'output_truncated':
      return format(t({ ctx: 'anti-halting recovery action' })`Truncated output`);
    case 'resumed':
    case 'resume_confirmed':
      return format(t({ ctx: 'anti-halting recovery action' })`Forward progress resumed`);
    case 'handed_back':
      return format(t({ ctx: 'anti-halting recovery action' })`Handed back to agent`);
    case 'exited':
      return format(t({ ctx: 'anti-halting recovery action' })`Subprocess exited`);
    case 'killed':
      return format(t({ ctx: 'anti-halting recovery action' })`Terminated by operator`);
    case 'cleared':
      return format(t({ ctx: 'anti-halting recovery action' })`Condition cleared`);
    default:
      return action;
  }
}

function renderInlineCode(text: string): JSX.Element {
  const parts = text.split(/(`[^`]+`)/g);
  return (
    <>
      {parts.map(segment =>
        segment.startsWith('`') && segment.endsWith('`') && segment.length > 2 ? (
          <code class="af-ah-inline-code">{segment.slice(1, -1)}</code>
        ) : (
          segment
        ),
      )}
    </>
  );
}

function returnedBannerText(
  outcome: 'handed_back' | 'exited' | 'killed',
  exitStatus?: number,
): string {
  if (outcome === 'exited' && exitStatus !== undefined) {
    const status = exitLabel(exitStatus);
    return format(
      t({
        comment: 'status: formatted exit label such as exit 0',
      })`Subprocess completed (${status}) — agent resumed`,
    );
  }
  if (outcome === 'killed') {
    return format(t`Subprocess terminated by operator`);
  }
  return format(t`Subprocess handed back to agent`);
}

/**
 * Native expandable Anti-Halting work row in the session feed: matches the
 * exact 24 px work-line grammar of tool/command rows at rest, and expands
 * in-place to show classification, diagnostic evidence, agent feedback, and
 * (when live) an interactive subprocess `<TerminalPanel>`.
 */
function AntiHaltingRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const ah = () => item().antiHalting;
  const open = () => props.ctx.expansion.isExpanded(item().id);
  const tone = () => ah()?.severity ?? 'info';
  const badge = () => {
    const info = ah();
    if (!info) return format(t({ ctx: 'anti-halting event badge' })`Anti-Halt`);
    if (info.returnedOutcome && info.eventKind === 'interactive_backgrounded') {
      return info.returnedOutcome === 'killed'
        ? format(t({ ctx: 'anti-halting event badge' })`PTY killed`)
        : format(t({ ctx: 'anti-halting event badge' })`PTY done`);
    }
    return antiHaltingBadgeLabel(info.eventKind, info.classification, info.ptyAttachable);
  };
  const primaryText = () => {
    const info = ah();
    if (!info) return item().subject || item().title;
    return info.command || info.summary || item().title;
  };
  const rightParts = (): Part[] => {
    const info = ah();
    if (!info) return [];
    const parts: Part[] = [];
    if (info.ptyAttachable) {
      parts.push({
        text: format(t({ ctx: 'live subprocess terminal status' })`PTY live`),
        cls: 'af-warn',
      });
    } else if (info.returnedOutcome) {
      parts.push({
        text:
          info.returnedOutcome === 'exited' && info.returnedExitStatus !== undefined
            ? exitLabel(info.returnedExitStatus)
            : antiHaltingActionLabel(info.returnedOutcome),
        cls: info.returnedOutcome === 'killed' ? 'af-fail' : undefined,
      });
    } else if (info.eventKind === 'resume_confirmed') {
      parts.push({ text: format(t({ ctx: 'anti-halting short status' })`Recovered`) });
    } else if (info.recoveryAction && info.recoveryAction !== 'timeout_extended') {
      const compactAction =
        info.recoveryAction === 'process_terminated'
          ? format(t({ ctx: 'anti-halting short status' })`Terminated`)
          : antiHaltingActionLabel(info.recoveryAction);
      parts.push({
        text: compactAction,
        cls: info.severity === 'danger' ? 'af-fail' : undefined,
      });
    }
    if (info.confidencePct !== undefined && info.confidencePct > 0) {
      parts.push({ text: `${info.confidencePct}%` });
    }
    if (info.diagnosticLevel) {
      parts.push({ text: info.diagnosticLevel });
    }
    return parts;
  };
  const hasSubstantialEvidence = () => {
    const info = ah();
    if (!info) return false;
    return Boolean(
      info.ptyAttachable ||
        (info.evidence?.processTree && info.evidence.processTree.length > 0) ||
        info.evidence?.bundlePath ||
        (info.evidence?.stdoutTail && info.evidence.stdoutTail.length > 4),
    );
  };
  const wasInteractive = () => {
    const info = ah();
    return Boolean(
      info &&
        (info.ptyAttachable ||
          info.eventKind === 'interactive_backgrounded' ||
          info.eventKind === 'command_handed_to_person'),
    );
  };
  return (
    <div
      class="af-card"
      data-anti-halting-row
      data-anti-halting-kind={ah()?.eventKind}
      data-anti-halting-pty={
        ah()?.ptyAttachable ? 'live' : ah()?.returnedOutcome ? 'done' : undefined
      }
    >
      <Line
        item={item()}
        ctx={props.ctx}
        lead={
          <span class="af-ah-shield" data-tone={tone()} aria-hidden="true">
            <svg
              width="13"
              height="13"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
            </svg>
          </span>
        }
        right={<Detail parts={rightParts()} />}
      >
        <span class="af-ah-badge" data-tone={tone()}>
          {badge()}
        </span>
        <Subject
          text={primaryText()}
          title={ah()?.command ? `${ah()!.command}\n${ah()!.summary}` : primaryText()}
          mono={Boolean(ah()?.command)}
        />
      </Line>
      <Show when={open() && ah()}>
        {info => (
          <div class="af-ah-body" data-testid="anti-halting-expanded">
            <Show when={info().summary && info().summary !== primaryText()}>
              <p class="af-ah-summary">{info().summary}</p>
            </Show>
            <div class="af-ah-grid">
              <Show when={info().classification}>
                <div class="af-ah-kv">
                  <span class="af-ah-k">{format(t`Classification`)}</span>
                  <span class="af-ah-v">
                    {antiHaltingClassificationLabel(info().classification)}
                    {info().confidencePct !== undefined && info().confidencePct! > 0
                      ? ` (${info().confidencePct}%)`
                      : ''}
                  </span>
                </div>
              </Show>
              <Show when={info().diagnosticLevel}>
                <div class="af-ah-kv">
                  <span class="af-ah-k">{format(t`Diagnostic level`)}</span>
                  <span class="af-ah-v" data-mono>
                    {info().diagnosticLevel}
                  </span>
                </div>
              </Show>
              <Show when={info().recoveryAction}>
                <div class="af-ah-kv">
                  <span class="af-ah-k">{format(t`Recovery action`)}</span>
                  <span class="af-ah-v">{antiHaltingActionLabel(info().recoveryAction!)}</span>
                </div>
              </Show>
              <Show when={info().pid !== undefined || info().commandId}>
                <div class="af-ah-kv">
                  <span class="af-ah-k">{format(t`Process`)}</span>
                  <span class="af-ah-v" data-mono>
                    {[info().pid !== undefined ? `PID ${info().pid}` : '', info().commandId ?? '']
                      .filter(Boolean)
                      .join(' · ')}
                  </span>
                </div>
              </Show>
            </div>
            <Show when={info().evidence?.blockedState}>
              <div class="af-ah-note">
                <span class="af-ah-section-title">{format(t`Diagnostic evidence`)}</span>
                <span class="af-ah-note-text">{info().evidence!.blockedState}</span>
              </div>
            </Show>
            <Show when={info().evidence?.levels && info().evidence!.levels!.length > 0}>
              <div class="af-ah-section">
                <span class="af-ah-section-title">{format(t`Escalation ladder`)}</span>
                <pre class="af-ah-pre">{info().evidence!.levels!.join('\n')}</pre>
              </div>
            </Show>
            <Show
              when={
                info().evidence?.stdoutTail &&
                info().evidence!.stdoutTail!.length > 0 &&
                !wasInteractive()
              }
            >
              <div class="af-ah-section">
                <span class="af-ah-section-title">{format(t`Recent output`)}</span>
                <pre class="af-ah-pre">{info().evidence!.stdoutTail!.join('\n')}</pre>
              </div>
            </Show>
            <Show when={info().evidence?.processTree && info().evidence!.processTree!.length > 0}>
              <div class="af-ah-section">
                <div class="af-ah-section-head">
                  <span class="af-ah-section-title">{format(t`Process tree`)}</span>
                  <Show when={props.ctx.onInspectAntiHalting && hasSubstantialEvidence()}>
                    <button
                      type="button"
                      class="af-ah-inspect-btn"
                      data-testid="anti-halting-inspect-sidebar"
                      onClick={e => {
                        e.stopPropagation();
                        props.ctx.onInspectAntiHalting?.(item());
                      }}
                    >
                      {format(t`Inspect in sidebar`)}
                    </button>
                  </Show>
                </div>
                <pre class="af-ah-pre">{info().evidence!.processTree!.slice(0, 6).join('\n')}</pre>
              </div>
            </Show>
            <Show when={info().feedback}>
              <div class="af-ah-section">
                <span class="af-ah-section-title">{format(t`Feedback delivered to agent`)}</span>
                <p class="af-ah-feedback">{renderInlineCode(info().feedback!)}</p>
              </div>
            </Show>
            <Show when={info().returnedOutcome && wasInteractive()}>
              <div
                class="af-ah-returned-banner"
                data-tone={info().returnedOutcome === 'killed' ? 'danger' : 'success'}
                data-testid="anti-halting-returned-banner"
              >
                {returnedBannerText(info().returnedOutcome!, info().returnedExitStatus)}
              </div>
            </Show>
            <Show
              when={
                (info().ptyAttachable || (wasInteractive() && info().returnedOutcome)) &&
                props.ctx.renderSubprocessTerminal
              }
            >
              {render => (
                <div class="af-ah-terminal-slot" data-testid="anti-halting-subprocess-terminal">
                  <div class="af-ah-section-head">
                    <span class="af-ah-section-title">
                      {info().ptyAttachable
                        ? format(t`Live interactive subprocess terminal`)
                        : format(t`Interactive subprocess terminal`)}
                    </span>
                    <Show when={props.ctx.onInspectAntiHalting}>
                      <button
                        type="button"
                        class="af-ah-inspect-btn"
                        data-testid="anti-halting-open-terminal-sidebar"
                        onClick={e => {
                          e.stopPropagation();
                          props.ctx.onInspectAntiHalting?.(item());
                        }}
                      >
                        {format(t`Open in sidebar`)}
                      </button>
                    </Show>
                  </div>
                  {render()(item())}
                </div>
              )}
            </Show>
          </div>
        )}
      </Show>
    </div>
  );
}

/** An answer's accessible name: who answered, then the answer. */
function answerLabel(author: FeedItem['author'], answer: string): string {
  if (author.role === 'self') {
    return format(t({ comment: 'answer: the answer the signed-in person gave' })`You: ${answer}`);
  }
  const name = author.name;
  return format(t({ comment: 'name: who answered; answer: their answer' })`${name}: ${answer}`);
}

/**
 * The human answer folded into its question (the answer is shown once): a
 * reply line under the question, the answerer's mark, name and words, and
 * its time in the rail's time column.
 */
function AnswerReply(props: { question: FeedItem; ctx: Ctx }) {
  const q = () => props.question.question!;
  const answer = () => {
    const id = q().answerItemId;
    return id ? props.ctx.byId.get(id) : undefined;
  };
  const who = () => answer()?.author ?? q().answeredBy;
  const text = () => answer()?.text ?? q().answerText ?? q().answer ?? '';
  return (
    <Show when={q().answered && (who() || text())}>
      <div class="af-reply" style={{ '--af-author': who() ? authorColor(who()!) : undefined }}>
        <span class="af-reply-elbow" aria-hidden="true" />
        <div class="af-reply-bubble">
          {/* FST-B-40: no leading name; the avatar beside the reply names the answerer. */}
          <span
            class="af-reply-text"
            aria-label={who() ? answerLabel(who()!, text()) : undefined}
            dir="auto"
          >
            {text() || format(t({ ctx: 'question state' })`Answered`)}
          </span>
        </div>
        <span class="af-fill" />
        <span
          class="af-rail af-reply-rail"
          data-marked={who() ? '' : undefined}
          data-flow={railInFlow(props.ctx, answer() ?? props.question, !!who()) ? '' : undefined}
        >
          <span class="af-time">
            <Show when={answer()}>
              {a => <FeedTime item={a()} newest={timePinned(props.ctx, a(), !!who())} short />}
            </Show>
          </span>
          <span class="af-corner">
            <Show when={who()}>
              {author => (
                <span class="af-mark" data-avatar>
                  <PersonMark author={author()} />
                </span>
              )}
            </Show>
          </span>
        </span>
      </div>
    </Show>
  );
}

/**
 * FST-B-4 / FEED-33: open, a left bubble with a warning edge, "Question",
 * real buttons ≥ 32 px (the chosen one marked); answered, one line with the
 * answer folded in under it (`AnswerReply`).
 */
function QuestionBubble(props: { item: FeedItem; ctx: Ctx }) {
  const q = () => props.item.question;
  const answered = () => q()?.answered ?? false;
  const open = () => !answered() || props.ctx.expansion.isFull(props.item.id);
  const prompt = () => q()?.prompt || props.item.text || props.item.title;
  return (
    <>
      <Show
        when={open()}
        fallback={
          <div class="af-card">
            <Line
              item={props.item}
              ctx={props.ctx}
              lead={<span class="af-lead af-qmark" aria-hidden="true" />}
            >
              <span class="af-verb">
                {format(t({ ctx: 'verb: the agent asked a question' })`Asked`)}
              </span>
              <span class="min-w-0 truncate" title={prompt()} dir="auto">
                {prompt()}
              </span>
            </Line>
            <AnswerReply question={props.item} ctx={props.ctx} />
          </div>
        }
      >
        <div classList={{ 'af-card': answered() }}>
          <div class="af-grid">
            <Rail item={props.item} ctx={props.ctx} at="bubble" />
            <div class="af-bubble-row af-bubble-row--question">
              <div class="af-bubble af-question" data-answered={answered() ? '' : undefined}>
                <span class="af-question-label">
                  {format(t({ ctx: 'label of a question the agent asked' })`Question`)}
                </span>
                <Show when={answered()}>
                  <span class="af-question-close">
                    <Disclosure item={props.item} ctx={props.ctx} />
                  </span>
                </Show>
                <Prose source={prompt()} />
                <Show when={(q()?.choices.length ?? 0) > 0}>
                  <div class="af-choices">
                    <For each={q()!.choices}>
                      {(choice, i) => (
                        <button
                          type="button"
                          class="af-choice"
                          data-recommended={choice.recommended ? '' : undefined}
                          data-chosen={q()?.answerChoice === i() ? '' : undefined}
                          title={choice.description}
                          disabled={answered()}
                        >
                          {choice.label}
                          <Show when={choice.recommended}>
                            <span class="ms-1 text-[12px] text-secondary">
                              {format(t`(recommended)`)}
                            </span>
                          </Show>
                          <Show when={q()?.answerChoice === i()}>
                            <span class="ms-1 text-[12px] font-semibold">
                              {format(t({ ctx: 'the answer that was picked' })`· chosen`)}
                            </span>
                          </Show>
                        </button>
                      )}
                    </For>
                  </div>
                </Show>
                <Show when={(q()?.choices.length ?? 0) === 0 && !answered()}>
                  <input
                    type="text"
                    aria-label={format(t`Your answer`)}
                    placeholder={format(t`Type an answer…`)}
                    dir="auto"
                    class="mt-2 mb-1 h-8 w-full rounded-md px-2 text-[13px] text-primary"
                    style={{
                      border: '1px solid var(--border-interactive)',
                      background: 'var(--surface-input)',
                    }}
                  />
                </Show>
              </div>
            </div>
          </div>
          <AnswerReply question={props.item} ctx={props.ctx} />
        </div>
      </Show>
    </>
  );
}

/** `N hidden events`: the divider's label. */
function hiddenEvents(count: number): string {
  return format(
    tn(
      '{$count} hidden event',
      '{$count} hidden events',
      { count },
      {
        comment: 'count: the number of events the current detail level hides',
      },
    ),
  );
}

/** `Show N hidden events`: the divider's tooltip. */
function showHidden(count: number): string {
  return format(
    tn(
      'Show {$count} hidden event',
      'Show {$count} hidden events',
      { count },
      {
        comment: 'count: the number of events the current detail level hides',
      },
    ),
  );
}

/** FST-B-5 / FEED-29: `N hidden events`, centred on a rule across the whole column (FST-B-50); open, its technical rows. */
function HiddenDivider(props: { item: FeedItem; ctx: Ctx }) {
  const open = () => props.ctx.expansion.isExpanded(props.item.id);
  const count = () => props.item.hiddenCount ?? props.item.children.length;
  return (
    <>
      <div class="flex items-center">
        <div class="af-divider min-w-0 flex-1">
          <button
            type="button"
            class="af-divider-label"
            aria-expanded={open()}
            title={open() ? format(t`Hide these events`) : showHidden(count())}
            onClick={() => props.ctx.expansion.toggle(props.item.id)}
          >
            {hiddenEvents(count())}
          </button>
        </div>
        <Rail item={props.item} ctx={props.ctx} noMark />
      </div>
      <Show when={open()}>
        <div class="af-members">
          <RowList items={props.item.children} ctx={props.ctx} nested />
        </div>
      </Show>
    </>
  );
}

/** FEED-30: one muted mono line, never styled like an authored event. */
function TechnicalLine(props: { item: FeedItem; ctx: Ctx }) {
  const full = () => props.ctx.expansion.isFull(props.item.id);
  const text = () => join(props.item.title, props.item.detail);
  return (
    <div class="af-card">
      <Line item={props.item} ctx={props.ctx} lead={<Glyph>·</Glyph>} class="af-tech">
        <span class="af-tech-text" title={text()}>
          {text()}
        </span>
      </Line>
      <Show when={full() && props.item.text}>
        <pre
          class="af-out ps-5 whitespace-pre-wrap"
          dir="ltr"
          style={{ 'overflow-wrap': 'anywhere' }}
        >
          {props.item.text}
        </pre>
      </Show>
    </div>
  );
}

function SystemDivider(props: { item: FeedItem; ctx: Ctx }) {
  const text = () => join(props.item.title, props.item.detail);
  return (
    <>
      <div class="flex items-center">
        <div class="af-divider min-w-0 flex-1" title={props.item.text || text()}>
          <span class="af-divider-label">{text()}</span>
        </div>
        <Rail item={props.item} ctx={props.ctx} noMark />
      </div>
    </>
  );
}

// =============================================================================
// Lists
// =============================================================================

/** A user message that answers a question is shown inside that question (once). */
const foldedIn = (ctx: Ctx, item: FeedItem) =>
  item.answerOf !== undefined && ctx.byId.get(item.answerOf)?.question?.answerItemId === item.id;

/** The rows a list shows: not hidden by the level, not folded into a question. */
const visibleIn = (ctx: Ctx, items: readonly FeedItem[]) =>
  items.filter(item => !invisible(item) && !foldedIn(ctx, item));

function RowList(props: {
  items: FeedItem[];
  ctx: Ctx;
  nested?: boolean;
  /** The virtual list's window over the visible rows (the top-level list only). */
  window?: { start: number; end: number } | undefined;
  /** A rendered row's element, for the virtual list's measurement. */
  measure?: ((id: string, element: HTMLElement) => void) | undefined;
}) {
  const visible = createMemo(() => visibleIn(props.ctx, props.items));
  const start = () => props.window?.start ?? 0;
  const shown = createMemo(() =>
    props.window ? visible().slice(props.window.start, props.window.end + 1) : visible(),
  );
  return (
    <For each={shown()}>
      {(item, shownIndex) => {
        const i = () => shownIndex() + start();
        const previous = () => (i() > 0 ? visible()[i() - 1] : undefined);
        return (
          <>
            <Show when={!props.nested && i() > 0 && props.ctx.beforeRow}>
              {before => before()(item, i())}
            </Show>
            <Row
              item={item}
              ctx={props.ctx}
              ref={element => props.measure?.(item.id, element)}
              gap={gapBefore(item, previous())}
              stripPrev={previous() !== undefined && isStrip(previous()!) && isStrip(item)}
              nested={props.nested ?? false}
            />
          </>
        );
      }}
    </For>
  );
}

/** `This turn's N events`: the unfolded entries' accessible name. */
function turnEvents(count: number): string {
  return format(
    tn(
      "This turn's {$count} event",
      "This turn's {$count} events",
      { count },
      {
        comment: 'count: the number of events in the agent turn',
      },
    ),
  );
}

/** `Hide the turn's N events`: folds an executive summary's entries. */
function hideTurnEvents(count: number): string {
  return format(
    tn(
      "Hide the turn's {$count} event",
      "Hide the turn's {$count} events",
      { count },
      {
        comment: 'count: the number of events in the agent turn',
      },
    ),
  );
}

/** `Show everything in this turn (N events)`: unfolds an executive summary's entries. */
function showTurnEvents(count: number): string {
  return format(
    tn(
      'Show everything in this turn ({$count} event)',
      'Show everything in this turn ({$count} events)',
      { count },
      { comment: 'count: the number of events in the agent turn' },
    ),
  );
}

/**
 * FST-B-19: the Executive placeholder that ends a finished agent turn — the
 * turn summary in the agent's prose styles with its model mark, then one
 * quiet row that reveals, in place and below it, the turn's entries in the
 * Compact form.
 */
function ExecutiveSummary(props: {
  item: FeedItem;
  ctx: Ctx;
  turn: { entries: FeedItem[]; count: number; markdown: string };
}) {
  const open = () => props.ctx.expansion.isExpanded(props.item.id);
  const count = () => props.turn.count;
  /** The turn's events unfold BELOW the expand row (the summary is read first and never moves). */
  const entries = (
    <div class="af-exec-entries" aria-label={turnEvents(count())}>
      {/* The summary carries the turn's mark; its entries do not repeat it.
          The entries are inside one conversation event (the turn), so no fork
          point stands between them (TDP-AREQ7): fork points are only between
          top-level rows. */}
      <RowList
        items={props.turn.entries}
        ctx={
          Object.create(props.ctx, {
            marked: { value: () => false },
            beforeRow: { value: undefined },
          }) as Ctx
        }
      />
    </div>
  );
  return (
    <div class="af-exec">
      <div class="af-grid">
        <Rail item={props.item} ctx={props.ctx} at="prose" />
        <div class="af-main af-exec-body">
          <Prose source={props.turn.markdown} variant="exec" />
        </div>
      </div>
      <button
        type="button"
        class="af-exec-expand"
        data-executive-expand
        aria-expanded={open()}
        onClick={() => props.ctx.expansion.toggle(props.item.id)}
      >
        {/* Mirrored in right to left layouts on a wrapper, so it composes after the open rotation. */}
        <span class="inline-flex rtl:-scale-x-100">
          <svg
            width="12"
            height="12"
            viewBox="0 0 12 12"
            aria-hidden="true"
            class="af-exec-chevron"
          >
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
        {open() ? hideTurnEvents(count()) : showTurnEvents(count())}
      </button>
      <Show when={open()}>{entries}</Show>
    </div>
  );
}

/** From this many top-level rows the list renders only the rows near the viewport. */
const VIRTUAL_FROM = 150;

/** What a row shows, as a string: equal signatures render the same (rows memo). */
const signatures = new WeakMap<FeedItem, string>();
function rowSignature(item: FeedItem): string {
  const known = signatures.get(item);
  if (known !== undefined) return known;
  const signature = [
    item.id,
    item.kind,
    item.state,
    item.title,
    item.detail,
    item.subject,
    item.text.length,
    item.endMs,
    item.failed,
    item.moreLines,
    item.allLines.length,
    item.showMark,
    item.model?.id ?? '',
    item.question ? `${item.question.answered}|${item.question.answerItemId ?? ''}` : '',
    item.antiHalting
      ? `${item.antiHalting.ptyAttachable}|${item.antiHalting.returnedOutcome ?? ''}|${item.antiHalting.returnedExitStatus ?? ''}|${item.antiHalting.severity}`
      : '',
    item.pipeline?.stages.map(stage => `${stage.status}:${stage.outputBytes}`).join(',') ?? '',
    groupKindsOf(item)?.join(',') ?? '',
    executiveOf(item)?.markdown ?? '',
    item.children.map(rowSignature).join(';'),
  ].join('\u0001');
  signatures.set(item, signature);
  return signature;
}

export function ActivityFeedView(props: ActivityFeedViewProps) {
  /** FST-B-25: read defensively (undefined outside the GUI stories: Compact). */
  const guiStyle = (): GuiStyle | undefined =>
    (props as { guiStyle?: GuiStyle }).guiStyle ?? undefined;
  // The rows, the same object for a row that did not change, so a live
  // update re-renders only the rows it touched (a question being answered
  // keeps its input; an open row keeps its state).
  const rows = createMemo<FeedItem[]>(previous => {
    const next = rowsFor(props.items, guiStyle());
    const before = new Map((previous ?? []).map(row => [row.id, row]));
    return next.map(row => {
      const old = before.get(row.id);
      return old && rowSignature(old) === rowSignature(row) ? old : row;
    });
  });
  const newestId = createMemo(() => newestItemId(rows()));
  const byId = createMemo(() => {
    const map = new Map<string, FeedItem>();
    walkItems(props.items, item => map.set(item.id, item));
    return map;
  });
  const exchanges = createMemo(() => exchangeIndex(props.source?.events ?? []));
  const [menu, setMenu] = createSignal<RowMenuState | undefined>();
  const toast = createToast();
  const openExchange = (id: string) => props.onOpenExchange?.(id);
  const actions: RowActionsApi = {
    exchangeOf: item => (fromExchange(item) ? exchangeIdOf(item, exchanges()) : undefined),
    openExchange,
    openMenu: (item, x, y, returnTo) => {
      const id = actions.exchangeOf(item);
      if (!id) return;
      const level = props.expansion.level(item.id);
      setMenu({
        x,
        y,
        returnTo: returnTo ?? (document.activeElement as HTMLElement | null),
        items: [
          ...(props.onOpenExchange
            ? [
                {
                  label: format(t`Open in LLM`),
                  hint: id,
                  rawLlm: true,
                  run: () => openExchange(id),
                },
              ]
            : []),
          ...(openable(item)
            ? [
                {
                  label: level > 0 ? collapseLabel() : expandLabel(),
                  run: () => props.expansion.setLevel(item.id, level > 0 ? 0 : 1),
                },
              ]
            : []),
          {
            label: format(t`Copy text`),
            run: () => {
              const text = item.command ?? (item.text || item.title);
              void navigator.clipboard?.writeText(text).catch(() => undefined);
              toast.show(format(t`Copied`));
            },
          },
        ],
      });
    },
  };
  /**
   * FST-9 per turn: the model marks the first entry of every run of the same
   * author and model, so a turn whose work strips interleave with a
   * sub-agent's restarts the agent's run each time. Feed keeps the mark on
   * the turn's first agent entry and on a real model change (the agent's,
   * or a sub-agent's own), not on every return from a strip.
   */
  const turns = createMemo(() => {
    const marks = new Set<string>();
    const starts = new Set<string>();
    const quiet = new Set<string>();
    /** The agent lane just followed a human message: its first mark's time is quiet (FST-B-41). */
    let afterHuman = false;
    let current = '';
    let agentKey = '';
    let subKey = '';
    for (const item of rows()) {
      if (invisible(item) || item.answerOf !== undefined) continue;
      const l = lane(item);
      const laneChanged = l !== current;
      if (laneChanged) {
        afterHuman = l === 'agent' && current.startsWith('human:');
        current = l;
        agentKey = '';
        subKey = '';
        if (l === 'agent') starts.add(item.id);
      }
      if (!item.showMark && !executiveOf(item)) continue;
      if (executiveOf(item)) {
        marks.add(item.id);
        agentKey = item.model?.id ?? '';
      } else if (item.author.role === 'agent') {
        const key = item.model?.id ?? '';
        if (key !== agentKey) marks.add(item.id);
        agentKey = key;
      } else if (item.author.role === 'subagent') {
        const key = `${item.author.name}|${item.model?.id ?? ''}`;
        if (key !== subKey) marks.add(item.id);
        subKey = key;
      } else if (laneChanged || item.kind !== 'user') {
        // FST-B-36: a human's avatar once per run of their consecutive messages.
        marks.add(item.id);
      }
      // FST-B-41: the agent's first mark after a human message (an executive
      // summary closes its turn, so its time says something: it stays).
      if (afterHuman && marks.has(item.id)) {
        if (!executiveOf(item)) quiet.add(item.id);
        afterHuman = false;
      }
    }
    return { marks, starts, quiet };
  });
  const topLevel = createMemo(() => new Set(rows().map(item => item.id)));

  const ctx: Ctx = {
    marked: item => (topLevel().has(item.id) ? turns().marks.has(item.id) : item.showMark),
    turnStart: item => turns().starts.has(item.id),
    quietTime: item => turns().quiet.has(item.id),
    expansion: props.expansion,
    get byId() {
      return byId();
    },
    get verbosity() {
      return props.verbosity;
    },
    get newestId() {
      return newestId();
    },
    get onOpenInRawLlm() {
      return props.onOpenInRawLlm;
    },
    get guiStyle() {
      return guiStyle();
    },
    get detailed() {
      return props.verbosity >= 2 || guiStyle() === 'detailed' || guiStyle() === 'full';
    },
    get renderCard() {
      return props.renderCard;
    },
    get beforeRow() {
      return props.beforeRow;
    },
    get isDimmed() {
      return props.isDimmed;
    },
    get linked() {
      return props.linked;
    },
    get cardIdOf() {
      return props.cardIdOf;
    },
    get onOpenFileLink() {
      return props.onOpenFileLink;
    },
    get renderSubprocessTerminal() {
      return props.renderSubprocessTerminal;
    },
    get onInspectAntiHalting() {
      return props.onInspectAntiHalting;
    },
    actions,
  };
  /**
   * TDP-AREQ25 / FST-B-55: a long session is a virtual list — only the
   * top-level rows near the viewport are in the DOM, between two spacers,
   * measured as they render (createRowVirtualizer); a seek is an index
   * lookup and a scroll, not a layout of the whole session.
   */
  const visibleTop = createMemo(() => visibleIn(ctx, rows()));
  const [listRef, setListRef] = createSignal<HTMLElement>();
  const virtualized = () => props.scroller !== undefined && visibleTop().length > VIRTUAL_FROM;
  const virtual = createRowVirtualizer({
    keys: createMemo(() => visibleTop().map(item => item.id)),
    container: () => props.scroller?.(),
    list: listRef,
    enabled: virtualized,
    estimate: 48,
    keep: () => {
      const id = props.keepRowId;
      if (id === undefined) return undefined;
      const index = visibleTop().findIndex(item => item.id === id);
      return index < 0 ? undefined : index;
    },
  });
  createEffect(() => {
    const element = props.scroller?.();
    if (!element) return;
    const update = () => virtual.update();
    element.addEventListener('scroll', update, { passive: true });
    update();
    onCleanup(() => element.removeEventListener('scroll', update));
  });
  // A seek (TDP-AREQ7): the first top-level row at or after the moment goes to
  // the top, outlined briefly.
  let outlineTimer: ReturnType<typeof setTimeout> | undefined;
  onCleanup(() => clearTimeout(outlineTimer));
  createEffect(
    on(
      () => props.seek,
      seek => {
        if (!seek) return;
        const list = visibleTop();
        let index = list.findIndex(item => item.startMs >= seek.at);
        if (index < 0) index = list.length - 1;
        if (index < 0) return;
        const id = list[index]!.id;
        const land = () => {
          virtual.scrollToIndex(index);
          const row = listRef()?.querySelector<HTMLElement>(
            `:scope > * [data-feed-row][data-row-id="${CSS.escape(id)}"], :scope > [data-feed-row][data-row-id="${CSS.escape(id)}"]`,
          );
          if (row && !virtualized()) {
            const scroller = props.scroller?.();
            if (scroller)
              scroller.scrollTop +=
                row.getBoundingClientRect().top - scroller.getBoundingClientRect().top;
          }
          return row;
        };
        land();
        // The rows it brought into view are measured on the next frame: land again.
        requestAnimationFrame(() => {
          const row = land();
          listRef()?.setAttribute('data-seek-row', id);
          row?.setAttribute('data-seek', '');
          clearTimeout(outlineTimer);
          outlineTimer = setTimeout(() => {
            row?.removeAttribute('data-seek');
            listRef()?.removeAttribute('data-seek-row');
          }, 1500);
        });
        props.onSeeked?.(id);
      },
    ),
  );
  return (
    <div
      class="af-feed"
      data-testid="activity-feed-rows"
      data-gui-style={guiStyle() ?? 'compact'}
      data-spacing={(props as { spacing?: string }).spacing ?? 'comfortable'}
    >
      <div
        ref={setListRef}
        data-row-count={visibleTop().length}
        data-window={`${virtual.range().start}-${virtual.range().end}`}
      >
        <div style={{ height: `${virtual.topPad()}px` }} aria-hidden="true" />
        <RowList
          items={rows()}
          ctx={ctx}
          window={virtualized() ? virtual.range() : undefined}
          measure={virtualized() ? virtual.measure : undefined}
        />
        <div style={{ height: `${virtual.bottomPad()}px` }} aria-hidden="true" />
      </div>
      <RowMenu state={menu()} onClose={() => setMenu(undefined)} />
      <toast.Toast />
    </div>
  );
}
