/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feed style `chat` — Chat (style B, FST-B-1..7)
 * (specs/Design-System/WebUI/feed-styles.md §3). A conversation: humans
 * speak in bubbles (`self` right-aligned, other operators left-aligned with
 * their name inline), the agent answers in open prose on the page, and its
 * work between two messages is a quiet strip indented 12 px with a 2 px
 * guide in the author colour (agent neutral, sub-agent violet; a sub-agent's
 * own rows nest one more step). System rows are centred quiet lines like a
 * chat's date dividers. Every row reserves one right gutter (6 + 18 px) for
 * the model / person mark (FST-6, FST-9, FST-10), so the mark adds 0 px of
 * height and never overlaps text. Gaps: 4 px inside a turn, 12 px between
 * turns / author changes (FST-B-6, FEED-61). The renderer contract is in
 * styles.ts.
 */

import { For, Match, Show, Switch, type JSX } from 'solid-js';

import { Markdown } from '../../../components/markdown/Markdown';
import { AuthorMark, PersonMark, authorColor, authorTint } from './marks';
import type { FeedItem } from './model';
import type { FeedRendererProps } from './styles';
import { shownLines, type Expansion } from './useExpansion';

// =============================================================================
// Layout constants (px)
// =============================================================================

/** Header line of a work row (FST-B-3): 22 px at 13 px. */
const LINE = 22;
/** Output line: 12 px mono, 17 px lines. */
const OUT = 17;
/** Prose line: 14 px / 1.5. */
const PROSE = 21;
/** Bubble padding (top/bottom) and edge. */
const BUBBLE_PAD = 5;
/** Strip indent: 2 px guide + 10 px. */
const STRIP_PAD = 10;
const GAP_TURN = 4;
const GAP_CHANGE = 12;
const GAP_SYSTEM = 6;
/** Mark centred on the first text line: (line − 18) / 2. */
const markTop = (line: number) => Math.round((line - 18) / 2);

interface Ctx {
  expansion: Expansion;
  verbosity: number;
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

/** A row of the work strip (FST-B-3): agent work, or any row a sub-agent wrote other than its call. */
const isStrip = (item: FeedItem) =>
  !isDivider(item) &&
  (WORK_KINDS.has(item.kind) || (item.author.role === 'subagent' && item.kind !== 'question'));

/** Who speaks: humans by identity; the agent and its sub-agents are one turn. */
function lane(item: FeedItem): string {
  if (isDivider(item)) return 'system';
  if (item.kind === 'user') return `human:${item.author.id ?? item.author.name}`;
  return 'agent';
}

function gapBefore(item: FeedItem, previous: FeedItem | undefined): number {
  if (!previous) return 0;
  if (item.kind === 'technical' && previous.kind === 'technical') return 2;
  if (isDivider(item) || isDivider(previous)) return GAP_SYSTEM;
  return lane(item) === lane(previous) ? GAP_TURN : GAP_CHANGE;
}

/** Strip guide colour and indent: the sub-agent's own rows nest one step (FST-B-3). */
function guide(item: FeedItem): { color: string; indent: number } {
  if (item.kind === 'technical') return { color: 'transparent', indent: 0 };
  if (item.author.role === 'subagent') {
    return {
      color: authorTint(item.author, 70),
      indent: item.kind === 'subagent' ? 0 : 12,
    };
  }
  return { color: authorTint({ role: 'agent' }, 45), indent: 0 };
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

/** A shell call, whether the model gave it as a `command` or as a Bash / shell / exec tool (finding 2). */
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

// =============================================================================
// Small parts
// =============================================================================

/** A ≥ 24 px hit area on an 17–22 px line without changing its height (FEED-75). */
const HIT: JSX.CSSProperties = {
  'padding-top': '4px',
  'padding-bottom': '4px',
  'margin-top': '-4px',
  'margin-bottom': '-4px',
};

function MoreButton(props: { item: FeedItem; ctx: Ctx; more: number; label?: string }) {
  const full = () => props.ctx.expansion.isFull(props.item.id);
  return (
    <button
      type="button"
      class="ml-2 shrink-0 font-[family-name:var(--font-manrope)] text-[12px] not-italic text-secondary tabular-nums hover:text-primary hover:underline"
      style={HIT}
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

/** The state bullet (FEED-22): shape + colour; failures also say it in text. */
function Bullet(props: { item: FeedItem; error?: boolean }) {
  const color = () => {
    const item = props.item;
    if (item.state === 'running') return 'var(--brand-primary)';
    if (
      props.error ||
      item.state === 'failed' ||
      (item.exitCode !== undefined && item.exitCode !== 0) ||
      item.failed > 0
    )
      return 'var(--status-error)';
    return 'var(--status-success)';
  };
  return (
    <span
      aria-hidden="true"
      class="inline-flex w-4 shrink-0 justify-center text-[10px]"
      classList={{ 'animate-pulse': props.item.state === 'running' }}
      style={{ color: color() }}
    >
      ●
    </span>
  );
}

function Glyph(props: { children: JSX.Element; color?: string | undefined }) {
  return (
    <span
      aria-hidden="true"
      class="inline-flex w-4 shrink-0 justify-center text-[13px]"
      style={{ color: props.color ?? 'var(--text-secondary)' }}
    >
      {props.children}
    </span>
  );
}

/** A subject truncated in the middle (FEED-65): the head shrinks, the tail stays. */
function MiddleTruncate(props: {
  text: string;
  title?: string | undefined;
  mono?: boolean;
  middle?: boolean;
}) {
  const cut = () =>
    props.middle && props.text.length > 28 ? props.text.length - 14 : props.text.length;
  return (
    <span
      class="flex min-w-0 shrink-[4] overflow-hidden whitespace-pre"
      classList={{ 'font-mono text-[12px]': props.mono }}
      title={props.title ?? props.text}
    >
      <span class="min-w-0 truncate">{props.text.slice(0, cut())}</span>
      <span class="shrink-0">{props.text.slice(cut())}</span>
    </span>
  );
}

/** The one-line header of a work row (FST-B-3: A's line grammar at 22 px / 13 px). */
function HeaderLine(props: {
  lead: JSX.Element;
  verb?: string | undefined;
  verbStyle?: JSX.CSSProperties;
  subject?: string | undefined;
  subjectTitle?: string | undefined;
  mono?: boolean;
  /** Truncate the subject in the middle (paths, commands); else at the end. */
  middle?: boolean;
  right?: JSX.Element;
  onClick?: () => void;
  expanded?: boolean;
}) {
  const inner = (
    <>
      {props.lead}
      <Show when={props.verb}>
        <span class="shrink-0 font-medium text-primary" style={props.verbStyle}>
          {props.verb}
        </span>
      </Show>
      <Show when={props.subject}>
        {subject => (
          <MiddleTruncate
            text={subject()}
            title={props.subjectTitle}
            mono={props.mono ?? false}
            middle={props.middle ?? false}
          />
        )}
      </Show>
      <span class="min-w-2 flex-1" />
      {props.right}
    </>
  );
  const cls = 'flex w-full min-w-0 items-center gap-1.5 text-left text-[13px] text-secondary';
  return (
    <Show
      when={props.onClick}
      fallback={
        <div class={cls} style={{ height: `${LINE}px` }}>
          {inner}
        </div>
      }
    >
      <button
        type="button"
        class={`${cls} rounded-sm hover:bg-surface-hover`}
        style={{ height: `${LINE}px`, 'min-height': '24px', 'margin-bottom': '-2px' }}
        aria-expanded={props.expanded}
        onClick={() => props.onClick?.()}
      >
        {inner}
      </button>
    </Show>
  );
}

interface Part {
  text: string;
  color?: string | undefined;
  strong?: boolean;
  /** The separator before this part (default ` · `). */
  sep?: string;
}

/**
 * The right-side detail (finding 4): parts in priority order; what does not
 * fit wraps onto a clipped second line, so a part is dropped whole, never
 * cut mid-word. The tooltip keeps every part.
 */
function Detail(props: { parts: (Part | false | undefined)[]; title?: string }) {
  const parts = () => props.parts.filter((p): p is Part => !!p && p.text.length > 0);
  return (
    <Show when={parts().length > 0}>
      <span
        class="flex min-w-[40px] max-w-[60%] shrink flex-wrap content-start justify-end overflow-hidden text-[12px] tabular-nums"
        style={{
          height: `${LINE}px`,
          'line-height': `${LINE}px`,
          color: 'var(--text-secondary)',
        }}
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
              <span
                class="min-w-0 truncate"
                classList={{ 'font-medium': part.strong }}
                style={{ color: part.color }}
              >
                {part.text}
              </span>
            </span>
          )}
        </For>
      </span>
    </Show>
  );
}

/** A disclosure chevron: 10 px glyph in a 16 px slot; the whole header line is its ≥ 24 px hit area. */
function Chevron(props: { open: boolean }) {
  return (
    <span aria-hidden="true" class="inline-flex w-4 shrink-0 items-center justify-center">
      <svg
        width="10"
        height="10"
        viewBox="0 0 10 10"
        style={{
          transform: props.open ? 'rotate(90deg)' : undefined,
          transition: 'transform 120ms',
        }}
      >
        <path
          d="M3.5 1.5 7 5l-3.5 3.5"
          fill="none"
          stroke="currentColor"
          stroke-width="1.6"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
      </svg>
    </span>
  );
}

/** Output under a `⎿` connector (FEED-22/24): mono 12 / 17, stderr marked by `!` (FEED-23). */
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
  const canCollapse = () => props.ctx.expansion.isFull(props.item.id) && props.item.moreLines > 0;
  return (
    <Show when={lines().length > 0}>
      <div
        class="font-mono text-[12px] text-secondary"
        style={{ 'line-height': `${OUT}px`, 'padding-left': '6px' }}
      >
        <For each={lines()}>
          {(line, i) => (
            <div class="flex min-w-0">
              <span
                aria-hidden="true"
                class="w-4 shrink-0 select-none"
                style={{ color: 'var(--text-secondary)' }}
              >
                {i() === 0 ? '⎿' : ''}
              </span>
              <Show when={stderr()[i()]}>
                <span
                  class="w-3 shrink-0 font-semibold select-none"
                  style={{ color: 'var(--status-error)' }}
                  title="stderr / error line"
                >
                  !
                </span>
              </Show>
              <span
                class="min-w-0 whitespace-pre-wrap"
                style={{
                  'overflow-wrap': 'anywhere',
                  color: stderr()[i()] ? 'var(--text-primary)' : undefined,
                }}
              >
                {line || ' '}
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

/**
 * Agent / human prose (FEED-20, FEED-63): markdown at 14 / 1.5. The cap is
 * 29 em, not 70 ch (`ch` is a "0", wider than average text): ≤ ~67 real
 * characters a line.
 */
function Prose(props: { source: string; size?: number; italic?: boolean }) {
  return (
    <div
      class="min-w-0 [&_.ah-markdown_h1]:text-[16px] [&_.ah-markdown_h2]:text-[15px] [&_.ah-markdown_h3]:text-[14px] [&_.ah-markdown_p]:my-1 [&_.ah-markdown_ul]:my-1 [&_.ah-markdown_ol]:my-1 [&_.ah-markdown_ul]:list-disc [&_.ah-markdown_ol]:list-decimal [&_.ah-markdown_:is(ul,ol)]:pl-5 [&_.ah-markdown_:is(h1,h2,h3,h4,h5,h6)]:mt-2 [&_.ah-markdown_:is(h1,h2,h3,h4,h5,h6)]:mb-1 [&_.ah-markdown>:first-child]:mt-0 [&_.ah-markdown>:last-child]:mb-0"
      style={{
        '--chat-size': `${props.size ?? 14}px`,
        'font-size': `${props.size ?? 14}px`,
        'max-width': '29em',
        'font-style': props.italic ? 'italic' : undefined,
      }}
    >
      <Markdown
        source={props.source}
        class="[font-size:var(--chat-size)]! [line-height:1.5]!"
        testId="chat-prose"
      />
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
  /** The previous sibling is a strip row too: the gap goes inside the guide (continuous guide). */
  stripPrev: boolean;
  nested: boolean;
}

/**
 * One row: `[content][6 + 18 px mark gutter]`. The gap above sits on the
 * row itself (margin), or, inside a strip, as padding within the guide.
 */
function Row(props: RowProps) {
  const item = () => props.item;
  const strip = () => isStrip(item());
  const g = () => guide(item());
  const human = () => item().kind === 'user';
  const bubble = () => human() || item().kind === 'question';
  const firstLine = () =>
    bubble()
      ? BUBBLE_PAD + 1 + PROSE
      : item().kind === 'message' || item().kind === 'completed'
        ? PROSE
        : LINE;
  const gutter = () => !props.nested || item().showMark;
  const insideGap = () => (strip() && props.stripPrev ? props.gap : 0);
  const outsideGap = () => props.gap - insideGap();
  return (
    <div
      data-row-kind={item().kind}
      data-row-id={item().id}
      data-author={item().author.role}
      class="flex min-w-0"
      style={{ 'margin-top': `${outsideGap()}px` }}
    >
      <div
        class="min-w-0 flex-1"
        style={
          strip()
            ? {
                'margin-left': `${g().indent}px`,
                'border-left': `2px solid ${g().color}`,
                'padding-left': `${STRIP_PAD}px`,
                'padding-top': `${insideGap()}px`,
              }
            : { 'padding-top': `${insideGap()}px` }
        }
      >
        <RowBody item={item()} ctx={props.ctx} />
      </div>
      <Show when={gutter()}>
        <div
          class="flex w-[18px] shrink-0 justify-center"
          style={{
            'margin-left': '6px',
            'padding-top': `${insideGap() + markTop(firstLine())}px`,
          }}
        >
          <Show when={item().showMark}>
            <AuthorMark author={item().author} model={item().model} />
          </Show>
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
      <Match when={props.item.kind === 'question'}>
        <QuestionBubble item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'hidden'}>
        <HiddenDivider item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'technical'}>
        <TechnicalLine item={props.item} ctx={props.ctx} />
      </Match>
      <Match when={props.item.kind === 'other' && props.item.author.role === 'system'}>
        <SystemDivider item={props.item} />
      </Match>
    </Switch>
  );
}

/** FST-B-1: bubbles, `self` right-aligned without a name, operators left with the name inline. */
function UserBubble(props: { item: FeedItem; ctx: Ctx }) {
  const self = () => props.item.author.role === 'self';
  /**
   * The floated name does not count toward the bubble's shrink-to-fit width,
   * so a short one-line message would wrap early: size the bubble for the
   * name plus the text (≈ 0.56 em a character, capped by the 80 % max).
   */
  const minWidth = () => {
    const text = props.item.text.trim();
    if (self() || text.includes('\n') || text.length > 80) return undefined;
    return `min(80%, calc(${((props.item.author.name.length * 12) / 14 + text.length + 2) * 0.56}em + 20px))`;
  };
  return (
    <div class="flex" classList={{ 'justify-end': self() }}>
      <div
        class="min-w-0 max-w-[80%]"
        style={{
          'min-width': minWidth(),
          'font-size': '14px',
          background: authorTint(props.item.author, 8),
          border: `1px solid ${authorTint(props.item.author, 30)}`,
          'border-radius': '12px',
          'border-top-right-radius': self() ? '4px' : '12px',
          'border-top-left-radius': self() ? '12px' : '4px',
          padding: `${BUBBLE_PAD}px 10px`,
        }}
      >
        <Show when={!self()}>
          <span
            class="float-left mr-1.5 text-[12px] font-semibold"
            style={{ color: authorColor(props.item.author), 'line-height': `${PROSE}px` }}
          >
            {props.item.author.name}
          </span>
        </Show>
        <Prose source={props.item.text} />
      </div>
    </div>
  );
}

/** FST-B-2: the agent's prose on the page; FEED-34: the completion summary says "Completed". */
function MessageBlock(props: { item: FeedItem; ctx: Ctx }) {
  const shown = () => shownLines(props.item, props.ctx.expansion);
  const source = () => (shown().more > 0 ? shown().lines.join('\n') : props.item.text);
  return (
    <div>
      <Show when={props.item.kind === 'completed'}>
        <span
          class="float-left mr-1.5 inline-flex items-center gap-1 text-[12px] font-semibold text-secondary"
          style={{ 'line-height': `${PROSE}px` }}
        >
          <span aria-hidden="true" style={{ color: 'var(--status-success)' }}>
            ✓
          </span>
          Completed
        </span>
      </Show>
      <Prose source={source()} size={props.item.author.role === 'subagent' ? 13 : 14} />
      <Show when={props.item.moreLines > 0}>
        <div class="flex h-5 items-center">
          <MoreButton item={props.item} ctx={props.ctx} more={shown().more} />
        </div>
      </Show>
    </div>
  );
}

/** FEED-21: a one-line stub, the expander on the same line; expanded, muted italic prose. */
function ThoughtRow(props: { item: FeedItem; ctx: Ctx }) {
  const full = () => props.ctx.expansion.isFull(props.item.id);
  const first = () => props.item.allLines.find(line => line.trim()) ?? '';
  const multi = () => !full() && props.item.outputLines.length > 1;
  const rest = () => props.item.allLines.length - 1;
  return (
    <div>
      <button
        type="button"
        class="flex w-full min-w-0 items-center gap-1.5 rounded-sm text-left text-[13px] text-secondary italic hover:bg-surface-hover"
        style={{ height: `${LINE}px`, 'min-height': '24px', 'margin-bottom': '-2px' }}
        aria-expanded={full()}
        title={full() ? 'Collapse thought' : 'Show the whole thought'}
        onClick={() => props.ctx.expansion.toggleFull(props.item.id)}
      >
        <Glyph>✻</Glyph>
        <span class="min-w-0 max-w-[29em] truncate">{full() ? 'Thinking' : first()}</span>
        <span class="min-w-2 flex-1" />
        <span class="shrink-0 text-[12px] not-italic tabular-nums">
          {full() ? 'less' : rest() > 0 ? `+${rest()} ${rest() === 1 ? 'line' : 'lines'}` : ''}
        </span>
      </button>
      <Show when={full() || multi()}>
        <div class="pl-[22px] text-secondary">
          <Prose
            source={(full() ? props.item.allLines : props.item.outputLines.slice(1)).join('\n')}
            size={13}
            italic
          />
        </div>
      </Show>
    </div>
  );
}

/** FEED-22/27: `● Verb subject   detail`, output under `⎿`. */
function ToolRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const said = () => (detailRepeats(item()) ? '' : item().detail);
  const size = () => sizeParts(item(), said());
  return (
    <div>
      <HeaderLine
        lead={<Bullet item={item()} />}
        verb={item().subject ? item().verb : item().title}
        subject={item().subject}
        subjectTitle={item().fullPath ?? item().subject}
        middle
        right={
          <Detail
            parts={[
              item().state === 'failed' && { text: 'failed', color: 'var(--status-error)' },
              { text: said() },
              { text: size().lines },
              { text: formatDuration(item().durationMs) },
              { text: size().bytes },
            ]}
          />
        }
      />
      <Output item={item()} ctx={props.ctx} />
    </div>
  );
}

/** FEED-23: the command once, `$ cmd` in mono, `exit N` in text when non-zero, size on the line. */
function CommandRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const command = () => item().command ?? item().subject ?? item().title;
  const firstLine = () => command().split('\n')[0] ?? '';
  const multiline = () => command().includes('\n');
  const full = () => props.ctx.expansion.isFull(item().id);
  const code = () => exitOf(item());
  const bad = () => code() !== undefined && code() !== 0;
  /** The size, minus the `Exit code N` lines the output no longer shows (their bytes are unknown). */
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
    <div>
      <HeaderLine
        lead={<Bullet item={item()} error={bad()} />}
        verb="$"
        verbStyle={{ 'font-family': 'var(--font-jetbrains-mono)', 'font-size': '12px' }}
        subject={multiline() && !full() ? `${firstLine()} …` : firstLine()}
        subjectTitle={command()}
        mono
        middle
        right={
          <Detail
            parts={[
              bad() && { text: `exit ${code()}`, color: 'var(--status-error)', strong: true },
              { text: size().lines },
              { text: formatDuration(item().durationMs) },
              { text: size().bytes },
            ]}
          />
        }
      />
      <Show when={multiline() && full()}>
        <pre
          class="font-mono text-[12px] whitespace-pre-wrap text-primary"
          style={{ 'line-height': `${OUT}px`, 'padding-left': '22px', 'overflow-wrap': 'anywhere' }}
        >
          {command().split('\n').slice(1).join('\n')}
        </pre>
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
      <Show when={multiline() && item().moreLines === 0}>
        <div class="flex h-[17px] items-center pl-[22px]">
          <MoreButton item={item()} ctx={props.ctx} more={0} label="show full command" />
        </div>
      </Show>
    </div>
  );
}

/** FEED-26: `✎ path  +A −D` one line; at Detailed an inline diff ≤ 12 lines. */
function EditRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const diff = () => item().diff;
  const full = () => props.ctx.expansion.isFull(item().id);
  const lines = () => diff()?.lines ?? [];
  const showDiff = () => props.ctx.verbosity >= 2 && lines().length > 0;
  const shown = () => (full() ? lines() : lines().slice(0, 12));
  const more = () => lines().length - shown().length;
  return (
    <div>
      <HeaderLine
        lead={
          <Glyph color={item().state === 'failed' ? 'var(--status-error)' : undefined}>✎</Glyph>
        }
        verb={item().verb || 'Edit'}
        subject={diff()?.path ?? item().subject}
        subjectTitle={item().fullPath ?? item().subject}
        middle
        right={
          <Detail
            parts={
              diff()
                ? [
                    diff()!.change === 'added' && { text: 'new' },
                    { text: `+${diff()!.added}`, color: 'var(--proto-diff-add-fg)' },
                    diff()!.change !== 'added' && {
                      text: `−${diff()!.removed}`,
                      color: 'var(--proto-diff-del-fg)',
                      sep: ' ',
                    },
                  ]
                : [{ text: item().detail }]
            }
          />
        }
      />
      <Show when={showDiff()}>
        <div
          class="mt-0.5 mb-0.5 overflow-hidden rounded-sm font-mono text-[12px]"
          style={{ 'line-height': `${OUT}px`, 'margin-left': '22px' }}
        >
          <For each={shown()}>
            {(line, i) => (
              <div
                class="flex min-w-0"
                style={{
                  background:
                    line.type === '+'
                      ? 'var(--proto-diff-add-bg)'
                      : line.type === '-'
                        ? 'var(--proto-diff-del-bg)'
                        : 'transparent',
                  color:
                    line.type === '+'
                      ? 'var(--proto-diff-add-fg)'
                      : line.type === '-'
                        ? 'var(--proto-diff-del-fg)'
                        : 'var(--proto-diff-ctx-fg)',
                }}
              >
                <span aria-hidden="true" class="w-4 shrink-0 text-center select-none">
                  {line.type === ' ' ? '' : line.type === '-' ? '−' : '+'}
                </span>
                <span class="min-w-0 whitespace-pre-wrap" style={{ 'overflow-wrap': 'anywhere' }}>
                  {line.text || ' '}
                  <Show
                    when={
                      i() === shown().length - 1 && (more() > 0 || (full() && lines().length > 12))
                    }
                  >
                    <MoreButton item={item()} ctx={props.ctx} more={more()} />
                  </Show>
                </span>
              </div>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}

/** FEED-28 / AFP-AREQ3-4: one header line with a chevron; members indented with a guide. */
function GroupRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const open = () => props.ctx.expansion.isExpanded(item().id);
  const right = () => formatDuration(item().durationMs);
  return (
    <div>
      <HeaderLine
        lead={<Chevron open={open()} />}
        verb={item().verb}
        subject={item().subject.replace(/\s*·\s*\d+ failed\b/, '')}
        subjectTitle={item().subject}
        right={
          <Detail
            parts={[
              item().failed > 0 && {
                text: `${item().failed} failed`,
                color: 'var(--status-error)',
                strong: true,
              },
              { text: right() },
            ]}
          />
        }
        onClick={() => props.ctx.expansion.toggle(item().id)}
        expanded={open()}
      />
      <Show when={open()}>
        <div
          class="mt-0.5 ml-[7px] pl-[11px]"
          style={{ 'border-left': '1px solid var(--proto-rule)' }}
        >
          <RowList items={item().children} ctx={props.ctx} nested />
        </div>
      </Show>
    </div>
  );
}

/**
 * `Done (3 tool uses · 1.8k tokens · 4s)` as parts by priority (finding 4):
 * state, tool uses, duration, then tokens (dropped first).
 */
function subagentParts(detail: string, color: string | undefined): Part[] {
  const m = /^([^(]*?)\s*\((.*)\)\s*$/.exec(detail);
  if (!m) return [{ text: detail, color }];
  const inner = m[2]!.split(' · ').filter(Boolean);
  const isDuration = (p: string) => /^\d+(\.\d+)?\s*(ms|s|m)$|^\d+m \d+s$/.test(p);
  const isTokens = (p: string) => /\btokens?$/.test(p);
  const order = [
    ...inner.filter(p => !isDuration(p) && !isTokens(p)),
    ...inner.filter(isDuration),
    ...inner.filter(isTokens),
  ];
  return [{ text: m[1]!, color }, ...order.map(text => ({ text }))];
}

/** FEED-31: the sub-agent's call, its state line and its report, in its own (violet) strip. */
function SubagentRow(props: { item: FeedItem; ctx: Ctx }) {
  const item = () => props.item;
  const name = () => item().author.name;
  const task = () => item().subagentName ?? item().subject;
  const failed = () => item().state === 'failed';
  return (
    <div>
      <HeaderLine
        lead={<Bullet item={item()} />}
        verb={name()}
        verbStyle={{ color: authorColor(item().author) }}
        subject={task() && task() !== name() ? task() : undefined}
        right={
          <Detail
            title={item().detail}
            parts={subagentParts(item().detail, failed() ? 'var(--status-error)' : undefined)}
          />
        }
      />
      <Show when={item().outputLines.length > 0 || item().children.length > 0}>
        <div class="pl-[22px]">
          <Show when={item().outputLines.length > 0}>
            <div class="text-secondary">
              <Prose source={shownLines(item(), props.ctx.expansion).lines.join('\n')} size={13} />
            </div>
            <Show when={item().moreLines > 0}>
              <div class="flex h-5 items-center">
                <MoreButton
                  item={item()}
                  ctx={props.ctx}
                  more={shownLines(item(), props.ctx.expansion).more}
                />
              </div>
            </Show>
          </Show>
          <Show when={item().children.length > 0}>
            <button
              type="button"
              class="text-[12px] text-secondary hover:text-primary hover:underline"
              style={HIT}
              aria-expanded={props.ctx.expansion.isExpanded(item().id)}
              onClick={() => props.ctx.expansion.toggle(item().id)}
            >
              {props.ctx.expansion.isExpanded(item().id)
                ? 'Hide steps'
                : `Show ${item().children.length} steps`}
            </button>
            <Show when={props.ctx.expansion.isExpanded(item().id)}>
              <RowList items={item().children} ctx={props.ctx} nested />
            </Show>
          </Show>
        </div>
      </Show>
    </div>
  );
}

/** FST-B-4 / FEED-33: a left bubble with a warning edge, "Question", real buttons ≥ 32 px. */
function QuestionBubble(props: { item: FeedItem; ctx: Ctx }) {
  const q = () => props.item.question;
  const answered = () => q()?.answered ?? false;
  const open = () => !answered() || props.ctx.expansion.isFull(props.item.id);
  const prompt = () => q()?.prompt || props.item.text || props.item.title;
  return (
    <div
      class="min-w-0"
      style={{
        background: 'var(--proto-question-bg)',
        border: `1px solid ${answered() ? 'color-mix(in oklch, var(--status-warning) 45%, transparent)' : 'var(--proto-question)'}`,
        'border-radius': '12px',
        'border-top-left-radius': '4px',
        padding: `${BUBBLE_PAD}px 10px`,
        width: answered() && !open() ? '100%' : 'fit-content',
        'max-width': answered() && !open() ? '100%' : '80%',
      }}
    >
      <Show
        when={open()}
        fallback={
          <button
            type="button"
            class="flex w-full min-w-0 items-center gap-1.5 text-left text-[13px]"
            style={{ height: `${PROSE}px`, 'min-height': '24px', margin: '-1.5px 0' }}
            aria-expanded="false"
            onClick={() => props.ctx.expansion.toggleFull(props.item.id)}
          >
            <QuestionLabel />
            <span class="min-w-0 flex-1 truncate text-primary">{prompt()}</span>
            <span
              class="inline-flex shrink-0 items-center gap-1 text-[12px] font-semibold"
              style={{
                color: q()?.answeredBy ? authorColor(q()!.answeredBy!) : 'var(--text-secondary)',
              }}
            >
              ✓ Answered
              <Show when={q()?.answeredBy}>{by => <PersonMark author={by()} />}</Show>
            </span>
          </button>
        }
      >
        <QuestionLabel float />
        <Prose source={prompt()} />
        <Show when={(q()?.choices.length ?? 0) > 0}>
          <div class="mt-1.5 mb-0.5 flex flex-wrap gap-1.5">
            <For each={q()!.choices}>
              {choice => (
                <button
                  type="button"
                  class="min-h-8 rounded-md px-3 py-1 text-left text-[13px] text-primary hover:bg-surface-hover disabled:opacity-80"
                  style={{
                    border: `1px solid ${choice.recommended ? 'var(--proto-question)' : 'var(--border-popup)'}`,
                    background: 'var(--surface-page)',
                  }}
                  title={choice.description}
                  disabled={answered()}
                >
                  {choice.label}
                  <Show when={choice.recommended}>
                    <span class="ml-1 text-[12px] text-secondary">(recommended)</span>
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
            class="mt-1.5 mb-0.5 h-8 w-full rounded-md px-2 text-[13px] text-primary"
            style={{ border: '1px solid var(--border-popup)', background: 'var(--surface-input)' }}
          />
        </Show>
        <Show when={answered()}>
          <div class="flex h-6 items-center gap-2 text-[12px]">
            <span
              class="font-semibold"
              style={{
                color: q()?.answeredBy ? authorColor(q()!.answeredBy!) : 'var(--text-secondary)',
              }}
            >
              ✓ Answered{q()?.answeredBy ? ` by ${q()!.answeredBy!.name}` : ''}
              {q()?.answer ? `: ${q()!.answer}` : ''}
            </span>
            <MoreButton item={props.item} ctx={props.ctx} more={0} />
          </div>
        </Show>
      </Show>
    </div>
  );
}

function QuestionLabel(props: { float?: boolean }) {
  return (
    <span
      class="mr-1.5 inline-flex shrink-0 items-center gap-1 text-[12px] font-semibold text-primary"
      classList={{ 'float-left': props.float }}
      style={{ 'line-height': `${PROSE}px`, height: `${PROSE}px` }}
    >
      <span
        aria-hidden="true"
        class="inline-flex h-3.5 w-3.5 items-center justify-center rounded-full text-[11px] leading-none font-bold"
        style={{ background: 'var(--proto-question)', color: 'var(--surface-page)' }}
      >
        ?
      </span>
      Question
    </span>
  );
}

/** FST-B-5 / FEED-29: `· N hidden ·`, centred, quiet, focusable; expands into its technical rows. */
function HiddenDivider(props: { item: FeedItem; ctx: Ctx }) {
  const open = () => props.ctx.expansion.isExpanded(props.item.id);
  return (
    <div>
      <div class="flex justify-center">
        <button
          type="button"
          class="rounded-sm px-2 text-[12px] text-secondary tabular-nums hover:text-primary"
          style={{ height: '26px', ...HIT }}
          aria-expanded={open()}
          title={open() ? 'Hide these events' : `Show ${props.item.hiddenCount ?? 0} hidden events`}
          onClick={() => props.ctx.expansion.toggle(props.item.id)}
        >
          <span class="inline-flex items-center">
            · {props.item.hiddenCount ?? props.item.children.length} hidden{' '}
            <Show when={open()} fallback="·">
              <Chevron open />
            </Show>
          </span>
        </button>
      </div>
      <Show when={open()}>
        <RowList items={props.item.children} ctx={props.ctx} nested />
      </Show>
    </div>
  );
}

/** FEED-30: one muted mono line ≤ 20 px, never styled like an authored event. */
function TechnicalLine(props: { item: FeedItem; ctx: Ctx }) {
  const full = () => props.ctx.expansion.isFull(props.item.id);
  const text = () => join(props.item.title, props.item.detail);
  return (
    <button
      type="button"
      class="block w-full min-w-0 text-left font-mono text-[11px] text-secondary hover:text-primary"
      classList={{ truncate: !full(), 'whitespace-pre-wrap': full() }}
      style={{ 'line-height': '18px', 'min-height': '18px', 'overflow-wrap': 'anywhere' }}
      title={text()}
      aria-expanded={full()}
      onClick={() => props.ctx.expansion.toggleFull(props.item.id)}
    >
      · {full() && props.item.text ? `${text()}\n${props.item.text}` : text()}
    </button>
  );
}

function SystemDivider(props: { item: FeedItem }) {
  const text = () => join(props.item.title, props.item.detail);
  return (
    <div
      class="flex items-center gap-2 text-[12px] text-secondary"
      style={{ height: '18px' }}
      title={props.item.text || text()}
    >
      <span class="h-px flex-1" style={{ background: 'var(--proto-rule)' }} />
      <span class="max-w-[80%] truncate">{text()}</span>
      <span class="h-px flex-1" style={{ background: 'var(--proto-rule)' }} />
    </div>
  );
}

// =============================================================================
// Lists
// =============================================================================

function RowList(props: { items: FeedItem[]; ctx: Ctx; nested?: boolean }) {
  const visible = () => props.items.filter(item => !invisible(item));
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
  const ctx: Ctx = {
    expansion: props.expansion,
    get verbosity() {
      return props.verbosity;
    },
  };
  return (
    <div class="flex flex-col px-3 py-3" data-testid="proto-chat-feed">
      <RowList items={props.items} ctx={ctx} />
    </div>
  );
}
