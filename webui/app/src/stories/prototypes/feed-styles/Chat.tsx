/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feed style `chat` — Chat (style B, feed-styles.md §3, round 3).
 *
 * A conversation: humans speak in bubbles (`self` right-aligned, other
 * operators left-aligned with their name inline, FST-B-1), the agent
 * answers in open prose on the page (FST-B-2), and its work between two
 * messages is a quiet strip behind a 2 px guide (agent neutral, sub-agent
 * violet; FST-B-3). System rows are centred dividers (FST-B-5). The look is
 * set by Chat.css (type scale, surfaces, rail); this file is structure.
 *
 * Round 3:
 *  - The rail (FST-B-8, FST-21..23): every row ends in the same three
 *    columns — disclosure, time, mark — so times and marks line up down the
 *    column. Prose rows float it (their first line gives way, the rest run
 *    the full measure); line rows end in it; bubbles carry it inside. The
 *    newest entry's time is always shown, the others on hover / focus, in
 *    a slot that exists at rest (0 px shift).
 *  - The ladder (FST-24..26, FST-B-9): the rail's disclosure steps every
 *    row rest → open → details → raw (a click on a work line's header does
 *    the same). An open work line becomes one contained surface inside the
 *    strip; the details panel and the raw event nest inside it.
 *  - Pipelines (FST-27/28): at rest the command is one line coloured per
 *    stage (`PipelineView` inline); open, the stages table sits between the
 *    header and the output.
 *
 * The renderer contract is in styles.ts.
 */

import { For, Match, Show, Switch, createMemo, type JSX } from 'solid-js';

import { Markdown } from '../../../components/markdown/Markdown';
import './Chat.css';
import { FeedDisclosure, FeedLadder, feedRowProps } from './FeedLadder';
import { FeedTime } from './FeedTime';
import { AuthorMark, PersonMark, authorColor } from './marks';
import { newestItemId, walkItems, type FeedItem } from './model';
import { PipelineView } from './PipelineView';
import { RawEvent } from './RawEvent';
import type { FeedRendererProps } from './styles';
import { shownLines, type Expansion } from './useExpansion';

interface Ctx {
  /** FST-9 in a turn: the mark on the turn's first entry and on a model change only. */
  marked: (item: FeedItem) => boolean;
  /** The first entry of an agent turn (a stronger first line). */
  turnStart: (item: FeedItem) => boolean;
  /** Every item by id (the folded answers, FST-B-4). */
  byId: Map<string, FeedItem>;
  expansion: Expansion;
  verbosity: number;
  /** `newestItemId(items)`: the row whose time is always shown (FST-21). */
  newestId: string;
  onOpenInRawLlm?: ((atMs: number) => void) | undefined;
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
  if (s < 60) return `${s < 10 ? s.toFixed(1) : Math.round(s)} s`;
  const m = Math.floor(s / 60);
  return `${m}m ${Math.round(s - m * 60)}s`;
}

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
    <span class="cr-mark">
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
 * The rail (FST-B-8): the disclosure (FST-24; on hover / focus / when open),
 * the time (FST-21/22) and the mark, in fixed columns.
 */
function Rail(props: {
  item: FeedItem;
  ctx: Ctx;
  float?: boolean;
  noMark?: boolean;
  /** The time is inside the bubble (FST-B-8): the rail is the corner only. */
  noTime?: boolean;
}) {
  const marked = () => props.ctx.marked(props.item) && !props.noMark;
  return (
    <div
      class="cr-rail"
      classList={{
        'cr-rail--float': props.float === true,
        'cr-rail--corner': props.noTime === true,
      }}
    >
      <Show when={marked()}>
        <FeedDisclosure item={props.item} expansion={props.ctx.expansion} />
      </Show>
      <Show when={!props.noTime}>
        <span class="cr-time">
          <FeedTime item={props.item} newest={props.item.id === props.ctx.newestId} />
        </span>
      </Show>
      <span class="cr-corner">
        <Show
          when={marked()}
          fallback={<FeedDisclosure item={props.item} expansion={props.ctx.expansion} />}
        >
          <Mark item={props.item} />
        </Show>
      </span>
    </div>
  );
}

/** A bubble's time, inside it on its top line (FST-B-8, FST-21/22). */
function BubbleTime(props: { item: FeedItem; ctx: Ctx }) {
  return (
    <span class="cr-bubble-time">
      <FeedTime item={props.item} newest={props.item.id === props.ctx.newestId} />
    </span>
  );
}

/** The ladder's levels 2–3 (and the stages at 1 unless the row draws them). */
function Ladder(props: { item: FeedItem; ctx: Ctx; pipeline?: boolean }) {
  return (
    <FeedLadder
      item={props.item}
      expansion={props.ctx.expansion}
      pipeline={props.pipeline ?? true}
      onOpenInRawLlm={props.ctx.onOpenInRawLlm}
      class="cr-ladder"
    />
  );
}

/** The ladder of a prose row or bubble, in one surface of its own (FST-26). */
function BoxLadder(props: { item: FeedItem; ctx: Ctx }) {
  return (
    <Show when={props.ctx.expansion.level(props.item.id) >= 2}>
      <div class="cr-box">
        <Ladder item={props.item} ctx={props.ctx} />
      </div>
    </Show>
  );
}

function MoreButton(props: { item: FeedItem; ctx: Ctx; more: number; label?: string }) {
  const full = () => props.ctx.expansion.isFull(props.item.id);
  return (
    <button
      type="button"
      class="cr-more"
      aria-expanded={full()}
      onClick={event => {
        event.stopPropagation();
        props.ctx.expansion.toggleFull(props.item.id);
      }}
    >
      {full() ? 'less' : (props.label ?? `… +${props.more} ${props.more === 1 ? 'line' : 'lines'}`)}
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
    <span class="cr-lead" aria-hidden="true">
      <span class="cr-dot" data-state={state()} />
    </span>
  );
}

function Glyph(props: { children: JSX.Element; color?: string | undefined }) {
  return (
    <span class="cr-lead" aria-hidden="true" style={{ color: props.color }}>
      {props.children}
    </span>
  );
}

const PENCIL = (
  <svg width="13" height="13" viewBox="0 0 16 16" fill="none" stroke="currentColor">
    <path
      d="M10.5 2.5 13.5 5.5 5.5 13.5H2.5V10.5Z"
      stroke-width="1.5"
      stroke-linejoin="round"
      stroke-linecap="round"
    />
  </svg>
);

const SPARK = (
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
      class="cr-subject"
      classList={{ 'cr-mono': props.mono === true }}
      title={props.title ?? props.text}
    >
      <span class="min-w-0 truncate">{props.text.slice(0, cut())}</span>
      <span class="shrink-0">{props.text.slice(cut())}</span>
    </span>
  );
}

interface Part {
  text: string;
  cls?: string | undefined;
  /** The separator before this part (default ` · `). */
  sep?: string;
}

/** The right-side detail: parts in priority order; what does not fit drops whole (tooltip keeps all). */
function Detail(props: { parts: (Part | false | undefined)[]; title?: string }) {
  const parts = () => props.parts.filter((p): p is Part => !!p && p.text.length > 0);
  return (
    <Show when={parts().length > 0}>
      <span
        class="cr-detail"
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
  class?: string;
}) {
  return (
    <div
      class={`cr-line${props.class ? ` ${props.class}` : ''}`}
      onClick={event => {
        if ((event.target as HTMLElement).closest('button, a, input')) return;
        if (window.getSelection()?.toString()) return;
        const button = (event.currentTarget as HTMLElement).querySelector<HTMLButtonElement>(
          '[data-fd-disclosure]',
        );
        button?.click();
      }}
    >
      {props.lead}
      {props.children}
      <span class="cr-fill" />
      {props.right}
      <Rail item={props.item} ctx={props.ctx} />
    </div>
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
  const lines = () => props.lines ?? shown().lines;
  const stderr = () => props.stderr ?? shown().stderr;
  const more = () => props.more ?? shown().more;
  const open = () => props.ctx.expansion.isFull(props.item.id);
  const canCollapse = () => open() && props.item.moreLines > 0;
  /** Numbered output: numbers stripped at rest, a gutter once open past the clamp (FEED-24). */
  const numbered = () => lines().length > 0 && lines().every(line => NUMBERED.test(line));
  const parse = (line: string) => {
    const m = numbered() ? NUMBERED.exec(line) : null;
    return m ? { n: m[1]!, text: m[2]! } : { n: '', text: line };
  };
  return (
    <Show when={lines().length > 0}>
      <div class="cr-out">
        <For each={lines()}>
          {(line, i) => (
            <div class="cr-out-line" data-stderr={stderr()[i()] ? '' : undefined}>
              <Show when={stderr()[i()]}>
                <span class="cr-out-gutter" title="stderr / error line">
                  !
                </span>
              </Show>
              <Show when={numbered() && canCollapse()}>
                <span class="cr-ln">{parse(line).n}</span>
              </Show>
              <span class="cr-out-text">
                {parse(line).text || ' '}
                <Show when={i() === lines().length - 1 && (more() > 0 || canCollapse())}>
                  <MoreButton item={props.item} ctx={props.ctx} more={more()} />
                </Show>
              </span>
            </div>
          )}
        </For>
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
 * ragged half-lines. Chat reflows a paragraph's single line breaks into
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
function Prose(props: { source: string; variant?: 'sub' | 'thought' }) {
  return (
    <div
      class="cr-prose"
      classList={{
        'cr-prose--sub': props.variant === 'sub',
        'cr-prose--thought': props.variant === 'thought',
      }}
    >
      <Markdown source={reflow(props.source)} testId="chat-prose" />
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
}

function Row(props: RowProps) {
  const item = () => props.item;
  const strip = () => isStrip(item()) && !props.nested;
  const insideGap = () => (strip() && props.stripPrev ? props.gap : 0);
  return (
    <div
      {...feedRowProps(item(), props.ctx.expansion)}
      data-author={item().author.role}
      data-turn-start={props.ctx.turnStart(item()) ? '' : undefined}
      data-measure={!strip() && !isDivider(item()) ? '' : undefined}
      class="cr"
      style={{
        'margin-top': `${props.gap - insideGap()}px`,
        '--cr-author': authorColor(item().author),
      }}
    >
      <Show when={strip()} fallback={<RowBody item={item()} ctx={props.ctx} />}>
        <div
          class="cr-strip"
          data-sub={
            item().author.role === 'subagent' && item().kind !== 'subagent' ? '' : undefined
          }
          data-sub-call={item().kind === 'subagent' ? '' : undefined}
          style={{ 'padding-top': `${insideGap()}px` }}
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

/** FST-B-1: bubbles, `self` right-aligned without a name, operators left with the name inline. */
function UserBubble(props: { item: FeedItem; ctx: Ctx }) {
  const self = () => props.item.author.role === 'self';
  /**
   * A floated name does not count toward the bubble's shrink-to-fit width,
   * so a short one-line message would wrap early: size the bubble for the
   * name plus the text (≈ 0.56 em a character, capped by the 80 % max).
   */
  const minWidth = () => {
    const text = props.item.text.trim();
    if (self() || text.includes('\n') || text.length > 80) return undefined;
    return `min(80%, calc(${((props.item.author.name.length * 12) / 14 + text.length + 2) * 0.56}em + 80px))`;
  };
  return (
    <>
      <Rail item={props.item} ctx={props.ctx} float noTime />
      <div class="cr-bubble-row" data-self={self() ? '' : undefined}>
        <div class="cr-bubble" style={{ 'min-width': minWidth() }}>
          <BubbleTime item={props.item} ctx={props.ctx} />
          <Show when={!self()}>
            <span class="cr-name">{props.item.author.name}</span>
          </Show>
          <Prose source={props.item.text} />
        </div>
      </div>
      <BoxLadder item={props.item} ctx={props.ctx} />
    </>
  );
}

/** FST-B-2: the agent's prose on the page, the rail floated; FEED-34: the completion says "Completed". */
function MessageBlock(props: { item: FeedItem; ctx: Ctx }) {
  const shown = () => shownLines(props.item, props.ctx.expansion);
  const source = () => (shown().more > 0 ? shown().lines.join('\n') : props.item.text);
  const sub = () => props.item.author.role === 'subagent';
  return (
    <div classList={{ 'cr-card': sub() }}>
      <Rail item={props.item} ctx={props.ctx} float />
      <Show when={props.item.kind === 'completed'}>
        <span class="cr-completed">
          <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true" fill="none">
            <path
              d="M2.5 6.5 5 9l4.5-6"
              stroke="currentColor"
              stroke-width="1.7"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
          Completed
        </span>
      </Show>
      <Prose source={source()} {...(sub() ? { variant: 'sub' as const } : {})} />
      <Show when={props.item.moreLines > 0}>
        <div class="flex h-6 items-center">
          <MoreButton item={props.item} ctx={props.ctx} more={shown().more} />
        </div>
      </Show>
      <Show when={sub()} fallback={<BoxLadder item={props.item} ctx={props.ctx} />}>
        <Ladder item={props.item} ctx={props.ctx} />
      </Show>
    </div>
  );
}

/** FEED-21: a one-line stub; open, the whole thought in muted italic prose. */
function ThoughtRow(props: { item: FeedItem; ctx: Ctx }) {
  const full = () => props.ctx.expansion.isFull(props.item.id);
  const first = () => props.item.allLines.find(line => line.trim()) ?? '';
  const multi = () => !full() && props.item.outputLines.length > 1;
  const rest = () => props.item.allLines.length - 1;
  return (
    <div class="cr-card">
      <Line
        item={props.item}
        ctx={props.ctx}
        lead={<Glyph>{SPARK}</Glyph>}
        right={<Detail parts={[{ text: !full() && rest() > 0 ? `+${rest()} lines` : '' }]} />}
      >
        <span class="min-w-0 truncate italic" title={first()}>
          {full() ? 'Thinking' : first()}
        </span>
      </Line>
      <Show when={full() || multi()}>
        <div class="pb-1 pl-5">
          <Prose
            source={(full() ? props.item.allLines : props.item.outputLines.slice(1)).join('\n')}
            variant="thought"
          />
        </div>
      </Show>
      <Ladder item={props.item} ctx={props.ctx} />
    </div>
  );
}

/** FEED-22/27: `● Verb subject   detail`, output under the connector. */
function ToolRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const said = () => (detailRepeats(item()) ? '' : item().detail);
  const size = () => sizeParts(item(), said());
  return (
    <div class="cr-card">
      <Line
        item={item()}
        ctx={props.ctx}
        lead={<Dot item={item()} />}
        right={
          <Detail
            parts={[
              item().state === 'failed' && { text: 'failed', cls: 'cr-fail' },
              { text: said() },
              { text: size().lines },
              { text: formatDuration(item().durationMs) },
              { text: size().bytes },
            ]}
          />
        }
      >
        <span class="cr-verb">{item().subject ? item().verb : item().title}</span>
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
      <Ladder item={item()} ctx={props.ctx} />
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
      const text =
        overall() !== undefined
          ? `exit ${overall()}`
          : stage
            ? `stage ${failedIndex()}: exit ${stage.exitCode ?? '?'}`
            : 'failed';
      return [{ text, cls: 'cr-fail' }];
    }
    if (recovered()) return [{ text: `ok · stage ${failedIndex()} failed`, cls: 'cr-warn' }];
    return [];
  };
  /** The size, minus the `Exit code N` lines the output no longer shows. */
  const size = () => {
    const removed = item().allLines.filter(line => EXIT_LINE.test(line)).length;
    if (!removed) return sizeParts(item());
    const n = item().allLines.length - removed;
    return { lines: n > 0 ? `${n} line${n === 1 ? '' : 's'}` : '', bytes: '' };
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
  return (
    <div class="cr-card">
      <Line
        item={item()}
        ctx={props.ctx}
        lead={<Dot item={item()} error={bad()} ok={!bad() && item().state !== 'running'} />}
        right={
          <Detail
            parts={[
              ...status(),
              { text: size().lines },
              { text: size().bytes },
              { text: formatDuration(item().durationMs) },
            ]}
          />
        }
      >
        <span class="cr-verb cr-mono">$</span>
        <Show
          when={item().pipeline && !multiline()}
          fallback={
            <Subject
              text={multiline() && !open() ? `${firstLine()} …` : firstLine()}
              title={command()}
              mono
              middle
            />
          }
        >
          <span class="cr-pipe" title={command()}>
            <PipelineView item={item()} layout="inline" showOutput={false} />
          </span>
        </Show>
      </Line>
      <Show when={multiline() && open()}>
        <pre
          class="cr-mono pl-5 whitespace-pre-wrap text-primary"
          style={{ 'line-height': '18px', 'overflow-wrap': 'anywhere' }}
        >
          {command().split('\n').slice(1).join('\n')}
        </pre>
      </Show>
      <Show when={open() && item().pipeline}>
        <PipelineView
          item={item()}
          layout="stages"
          showOutput={false}
          class="cr-stages mt-1 mb-2"
        />
      </Show>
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
      <Ladder item={item()} ctx={props.ctx} pipeline={false} />
    </div>
  );
}

/** FEED-26: `✎ path  +A −D` one line; Detailed adds the diff ≤ 12 lines, open shows it whole. */
function EditRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const diff = () => item().diff;
  const open = () => props.ctx.expansion.isFull(item().id);
  const lines = () => diff()?.lines ?? [];
  const showDiff = () => (open() || props.ctx.verbosity >= 2) && lines().length > 0;
  const shown = () => (open() ? lines() : lines().slice(0, 12));
  const more = () => lines().length - shown().length;
  return (
    <div class="cr-card">
      <Line
        item={item()}
        ctx={props.ctx}
        lead={
          <Glyph color={item().state === 'failed' ? 'var(--status-error)' : undefined}>
            {PENCIL}
          </Glyph>
        }
        right={
          <Detail
            parts={
              diff()
                ? [
                    createdFile(item()) && { text: 'new' },
                    { text: `+${diff()!.added}`, cls: 'cr-add' },
                    diff()!.change !== 'added' && {
                      text: `−${diff()!.removed}`,
                      cls: 'cr-del',
                      sep: ' ',
                    },
                  ]
                : [{ text: item().detail }]
            }
          />
        }
      >
        <span class="cr-verb">{item().verb || 'Edit'}</span>
        <Subject
          text={diff()?.path ?? item().subject}
          title={item().fullPath ?? item().subject}
          middle
          mono
        />
      </Line>
      <Show when={showDiff()}>
        <div class="cr-diff">
          <For each={shown()}>
            {(line, i) => (
              <div class="cr-diff-line" data-type={line.type}>
                <span class="cr-diff-sign" aria-hidden="true">
                  {line.type === ' ' ? '' : line.type === '-' ? '−' : '+'}
                </span>
                <span class="min-w-0 whitespace-pre-wrap" style={{ 'overflow-wrap': 'anywhere' }}>
                  {line.text || ' '}
                  <Show when={i() === shown().length - 1 && more() > 0}>
                    <MoreButton item={item()} ctx={props.ctx} more={more()} />
                  </Show>
                </span>
              </div>
            )}
          </For>
        </div>
      </Show>
      <Ladder item={item()} ctx={props.ctx} />
    </div>
  );
}

/** FEED-28 / AFP-AREQ3-4: one line; open, its members behind a hairline guide. */
function GroupRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const open = () => props.ctx.expansion.isExpanded(item().id);
  return (
    <div class="cr-card">
      <Line
        item={item()}
        ctx={props.ctx}
        lead={<Dot item={item()} group />}
        right={
          <Detail
            parts={[
              item().failed > 0 && { text: `${item().failed} failed`, cls: 'cr-fail' },
              { text: formatDuration(item().durationMs) },
            ]}
          />
        }
      >
        <span class="cr-verb">{item().verb}</span>
        <Show when={item().subject}>
          <Subject
            text={item().subject.replace(/\s*·\s*\d+ failed\b/, '')}
            title={item().subject}
          />
        </Show>
      </Line>
      <Show when={open()}>
        <div class="cr-members">
          <RowList items={item().children} ctx={props.ctx} nested />
        </div>
      </Show>
      <Ladder item={item()} ctx={props.ctx} />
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

/** FEED-31: the sub-agent's call, its state and its report, in its own violet strip. */
function SubagentRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const name = () => item().author.name;
  const task = () => item().subagentName ?? item().subject;
  const failed = () => item().state === 'failed';
  const open = () => props.ctx.expansion.isExpanded(item().id);
  return (
    <div class="cr-card">
      <Line
        item={item()}
        ctx={props.ctx}
        lead={<Dot item={item()} />}
        right={
          <Detail
            title={item().detail}
            parts={subagentParts(item().detail, failed() ? 'cr-fail' : undefined)}
          />
        }
      >
        <span class="cr-verb" style={{ color: 'var(--cr-author)' }}>
          {name()}
        </span>
        <Show when={task() && task() !== name()}>
          <Subject text={task()} />
        </Show>
      </Line>
      <Show when={item().outputLines.length > 0}>
        <div class="pl-5">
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
        <div class="pl-5">
          <Show
            when={open()}
            fallback={
              <button
                type="button"
                class="cr-more ml-0"
                aria-expanded="false"
                onClick={() => props.ctx.expansion.toggle(item().id)}
              >
                Show {item().children.length} steps
              </button>
            }
          >
            <div class="cr-members cr-sub-steps">
              <RowList items={item().children} ctx={props.ctx} nested />
            </div>
          </Show>
        </div>
      </Show>
      <Ladder item={item()} ctx={props.ctx} />
    </div>
  );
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
      <div class="cr-reply" style={{ '--cr-author': who() ? authorColor(who()!) : undefined }}>
        <span class="cr-reply-elbow" aria-hidden="true" />
        <div class="cr-reply-bubble">
          <Show when={who()}>
            {author => (
              <span class="cr-mark cr-reply-mark">
                <PersonMark author={author()} />
              </span>
            )}
          </Show>
          <span class="cr-reply-text">
            <Show when={who()}>
              <span class="cr-name cr-name--inline">
                {who()!.role === 'self' ? 'You' : who()!.name}
              </span>
            </Show>
            {text() || 'Answered'}
          </span>
        </div>
        <span class="cr-fill" />
        <span class="cr-time">
          <Show when={answer()}>
            {a => <FeedTime item={a()} newest={a().id === props.ctx.newestId} />}
          </Show>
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
  const answerItem = () => {
    const id = q()?.answerItemId;
    return id ? props.ctx.byId.get(id) : undefined;
  };
  const level = () => props.ctx.expansion.level(props.item.id);
  return (
    <>
      <Show
        when={open()}
        fallback={
          <div class="cr-card">
            <Line
              item={props.item}
              ctx={props.ctx}
              lead={<span class="cr-lead cr-qmark" aria-hidden="true" />}
            >
              <span class="cr-verb">Asked</span>
              <span class="min-w-0 truncate" title={prompt()}>
                {prompt()}
              </span>
            </Line>
            <AnswerReply question={props.item} ctx={props.ctx} />
          </div>
        }
      >
        <div classList={{ 'cr-card': answered() }}>
          <Rail item={props.item} ctx={props.ctx} float noTime />
          <div class="cr-bubble-row">
            <div class="cr-bubble cr-question" data-answered={answered() ? '' : undefined}>
              <BubbleTime item={props.item} ctx={props.ctx} />
              <span class="cr-question-label">Question</span>
              <Prose source={prompt()} />
              <Show when={(q()?.choices.length ?? 0) > 0}>
                <div class="cr-choices">
                  <For each={q()!.choices}>
                    {(choice, i) => (
                      <button
                        type="button"
                        class="cr-choice"
                        data-recommended={choice.recommended ? '' : undefined}
                        data-chosen={q()?.answerChoice === i() ? '' : undefined}
                        title={choice.description}
                        disabled={answered()}
                      >
                        {choice.label}
                        <Show when={choice.recommended}>
                          <span class="ml-1 text-[12px] text-secondary">(recommended)</span>
                        </Show>
                        <Show when={q()?.answerChoice === i()}>
                          <span class="ml-1 text-[12px] font-semibold">· chosen</span>
                        </Show>
                      </button>
                    )}
                  </For>
                </div>
              </Show>
              <Show when={(q()?.choices.length ?? 0) === 0 && !answered()}>
                <input
                  type="text"
                  aria-label="Your answer"
                  placeholder="Type an answer…"
                  class="mt-2 mb-1 h-8 w-full rounded-md px-2 text-[13px] text-primary"
                  style={{
                    border: '1px solid var(--cr-edge-strong)',
                    background: 'var(--surface-input)',
                  }}
                />
              </Show>
            </div>
          </div>
          <AnswerReply question={props.item} ctx={props.ctx} />
        </div>
      </Show>
      <Show when={level() >= 2}>
        <div class="cr-box">
          <Ladder item={props.item} ctx={props.ctx} />
          <Show when={level() >= 3 && answerItem()}>
            {a => <RawEvent events={a().rawEvents} />}
          </Show>
        </div>
      </Show>
    </>
  );
}

/** FST-B-5 / FEED-29: `N hidden events`, centred; open, its technical rows. */
function HiddenDivider(props: { item: FeedItem; ctx: Ctx }) {
  const open = () => props.ctx.expansion.isExpanded(props.item.id);
  const count = () => props.item.hiddenCount ?? props.item.children.length;
  return (
    <>
      <div class="flex items-center">
        <span class="w-[84px] shrink-0" />
        <div class="cr-divider min-w-0 flex-1">
          <button
            type="button"
            class="cr-divider-label"
            aria-expanded={open()}
            title={open() ? 'Hide these events' : `Show ${count()} hidden events`}
            onClick={() => props.ctx.expansion.toggle(props.item.id)}
          >
            {count()} hidden {count() === 1 ? 'event' : 'events'}
          </button>
        </div>
        <Rail item={props.item} ctx={props.ctx} noMark />
      </div>
      <Show when={open()}>
        <div class="cr-members">
          <RowList items={props.item.children} ctx={props.ctx} nested />
        </div>
      </Show>
      <Ladder item={props.item} ctx={props.ctx} />
    </>
  );
}

/** FEED-30: one muted mono line, never styled like an authored event. */
function TechnicalLine(props: { item: FeedItem; ctx: Ctx }) {
  const full = () => props.ctx.expansion.isFull(props.item.id);
  const text = () => join(props.item.title, props.item.detail);
  return (
    <div class="cr-card">
      <Line item={props.item} ctx={props.ctx} lead={<Glyph>·</Glyph>} class="cr-tech">
        <span class="cr-tech-text" title={text()}>
          {text()}
        </span>
      </Line>
      <Show when={full() && props.item.text}>
        <pre class="cr-out pl-5 whitespace-pre-wrap" style={{ 'overflow-wrap': 'anywhere' }}>
          {props.item.text}
        </pre>
      </Show>
      <Ladder item={props.item} ctx={props.ctx} />
    </div>
  );
}

function SystemDivider(props: { item: FeedItem; ctx: Ctx }) {
  const text = () => join(props.item.title, props.item.detail);
  return (
    <>
      <div class="flex items-center">
        <span class="w-[84px] shrink-0" />
        <div class="cr-divider min-w-0 flex-1" title={props.item.text || text()}>
          <span class="cr-divider-label">{text()}</span>
        </div>
        <Rail item={props.item} ctx={props.ctx} noMark />
      </div>
      <Ladder item={props.item} ctx={props.ctx} />
    </>
  );
}

// =============================================================================
// Lists
// =============================================================================

function RowList(props: { items: FeedItem[]; ctx: Ctx; nested?: boolean }) {
  /** A user message that answers a question is shown inside that question (once). */
  const folded = (item: FeedItem) =>
    item.answerOf !== undefined &&
    props.ctx.byId.get(item.answerOf)?.question?.answerItemId === item.id;
  const visible = () => props.items.filter(item => !invisible(item) && !folded(item));
  return (
    <For each={visible()}>
      {(item, i) => {
        const previous = () => (i() > 0 ? visible()[i() - 1] : undefined);
        return (
          <Row
            item={item}
            ctx={props.ctx}
            gap={gapBefore(item, previous())}
            stripPrev={previous() !== undefined && isStrip(previous()!) && isStrip(item)}
            nested={props.nested ?? false}
          />
        );
      }}
    </For>
  );
}

export function ChatFeed(props: FeedRendererProps) {
  const newestId = createMemo(() => newestItemId(props.items));
  const byId = createMemo(() => {
    const map = new Map<string, FeedItem>();
    walkItems(props.items, item => map.set(item.id, item));
    return map;
  });
  /**
   * FST-9 per turn: the model marks the first entry of every run of the same
   * author and model, so a turn whose work strips interleave with a
   * sub-agent's restarts the agent's run each time. Chat keeps the mark on
   * the turn's first agent entry and on a real model change (the agent's,
   * or a sub-agent's own), not on every return from a strip.
   */
  const turns = createMemo(() => {
    const marks = new Set<string>();
    const starts = new Set<string>();
    let current = '';
    let agentKey = '';
    let subKey = '';
    for (const item of props.items) {
      if (invisible(item) || item.answerOf !== undefined) continue;
      const l = lane(item);
      if (l !== current) {
        current = l;
        agentKey = '';
        subKey = '';
        if (l === 'agent') starts.add(item.id);
      }
      if (!item.showMark) continue;
      if (item.author.role === 'agent') {
        const key = item.model?.id ?? '';
        if (key !== agentKey) marks.add(item.id);
        agentKey = key;
      } else if (item.author.role === 'subagent') {
        const key = `${item.author.name}|${item.model?.id ?? ''}`;
        if (key !== subKey) marks.add(item.id);
        subKey = key;
      } else marks.add(item.id);
    }
    return { marks, starts };
  });
  const topLevel = createMemo(() => new Set(props.items.map(item => item.id)));
  const ctx: Ctx = {
    marked: item => (topLevel().has(item.id) ? turns().marks.has(item.id) : item.showMark),
    turnStart: item => turns().starts.has(item.id),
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
  };
  return (
    <div class="cr-feed" data-testid="proto-chat-feed">
      <RowList items={props.items} ctx={ctx} />
    </div>
  );
}
