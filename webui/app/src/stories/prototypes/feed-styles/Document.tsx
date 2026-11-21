/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feed style `document` — Document (style C, FST-C) (specs/Design-System/WebUI/feed-styles.md §4).
 *
 * A prose-first document: the agent's messages read as paragraphs
 * (15 px / 24 px, ≤ 66 ch), tool work becomes footnote-sized lines (13 px,
 * 20 px) under the paragraph they follow, outputs 12 px mono 16 px lines,
 * failures switch to `--text-primary` with the error glyph and `exit N`.
 * Authors live in a 64 px left margin (role word / name and time) when the
 * column is ≥ 560 px; below, the margin folds into an inline label before
 * the run's first line (FST-C-1). The model mark (or a human's person mark)
 * floats in the first line's box at the top-right (FST-6, FST-10) and gives
 * way to the hover actions (FEED-46). Renderer contract: styles.ts.
 */

import { For, Match, Show, Switch, createMemo, type JSX } from 'solid-js';

import { renderMarkdownToSafeHtml } from '../../../components/markdown/render-markdown';

import './Document.css';
import { AuthorMark, authorColor } from './marks';
import type { FeedAuthor, FeedItem } from './model';
import type { FeedRendererProps } from './styles';
import { shownLines, type Expansion } from './useExpansion';

// =============================================================================
// Small pieces
// =============================================================================

interface RowCtx {
  expansion: Expansion;
  verbosity: number;
}

const TIME = new Intl.DateTimeFormat('en-GB', {
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hour12: false,
});

function timeOf(ms: number): string {
  return Number.isFinite(ms) && ms > 0 ? TIME.format(new Date(ms)) : '';
}

/** The role word or name of the margin label (FST-C-1). */
function roleWord(author: FeedAuthor, kind: FeedItem['kind']): string {
  if (kind === 'question') return 'Question';
  switch (author.role) {
    case 'agent':
      return 'Agent';
    case 'subagent':
      return 'Sub-agent';
    case 'self':
      return 'You';
    case 'operator':
      // The margin holds a first name (FST-C-1); the full name is the tooltip.
      return author.name.split(/\s+/)[0] || author.name;
    default:
      return '';
  }
}

const isHuman = (author: FeedAuthor) => author.role === 'self' || author.role === 'operator';

/** Plain state glyphs (no emoji): done dot, failed cross, running ring, pen, thought. */
function Glyph(props: {
  kind: 'ok' | 'failed' | 'running' | 'edit' | 'thought' | 'agent' | 'tech';
}) {
  return (
    <span class="doc-glyph" aria-hidden="true">
      <Switch>
        <Match when={props.kind === 'ok'}>
          <svg width="14" height="14" viewBox="0 0 14 14">
            <circle cx="7" cy="7" r="2.75" fill="var(--status-success)" />
          </svg>
        </Match>
        <Match when={props.kind === 'failed'}>
          <svg
            width="14"
            height="14"
            viewBox="0 0 14 14"
            stroke="var(--status-error)"
            stroke-width="2"
            stroke-linecap="round"
          >
            <path d="M4 4l6 6M10 4l-6 6" />
          </svg>
        </Match>
        <Match when={props.kind === 'running'}>
          <svg
            class="doc-running"
            width="14"
            height="14"
            viewBox="0 0 14 14"
            fill="none"
            stroke="var(--brand-primary)"
            stroke-width="1.75"
          >
            <circle cx="7" cy="7" r="3.5" />
          </svg>
        </Match>
        <Match when={props.kind === 'edit'}>
          <svg
            width="14"
            height="14"
            viewBox="0 0 14 14"
            fill="none"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-linejoin="round"
          >
            <path d="M2.5 11.5l.6-2.6 6.3-6.3 2 2-6.3 6.3zM8.4 3.6l2 2" />
          </svg>
        </Match>
        <Match when={props.kind === 'thought'}>
          <svg
            width="14"
            height="14"
            viewBox="0 0 14 14"
            fill="none"
            stroke="currentColor"
            stroke-width="1.3"
            stroke-linecap="round"
          >
            <path d="M7 2.5v9M2.5 7h9M3.8 3.8l6.4 6.4M10.2 3.8l-6.4 6.4" />
          </svg>
        </Match>
        <Match when={props.kind === 'agent'}>
          <svg
            width="14"
            height="14"
            viewBox="0 0 14 14"
            fill="none"
            stroke="var(--author-subagent)"
            stroke-width="1.5"
            stroke-linecap="round"
            stroke-linejoin="round"
          >
            <path d="M4 2.5v5a2 2 0 0 0 2 2h4.5M8.5 7.5l2 2-2 2" />
          </svg>
        </Match>
        <Match when={props.kind === 'tech'}>
          <svg width="14" height="14" viewBox="0 0 14 14">
            <circle cx="7" cy="7" r="1.5" fill="currentColor" />
          </svg>
        </Match>
      </Switch>
    </span>
  );
}

function stateGlyph(item: FeedItem): 'ok' | 'failed' | 'running' {
  if (item.state === 'running') return 'running';
  if (item.state === 'failed' || item.failed > 0) return 'failed';
  return 'ok';
}

/** Shell tools a model may call instead of a `command` (one grammar for both, FEED-23). */
const SHELL_TOOL =
  /^(?:bash|shell|sh|exec|exec_command|local_shell|run_shell_command|run_terminal_cmd)$/i;

function isShell(item: FeedItem): boolean {
  return (
    item.kind === 'command' || (item.kind === 'tool' && SHELL_TOOL.test(item.tool ?? item.verb))
  );
}

/** `62 B · 2 lines` → the facts in priority order: lines before bytes (finding 4). */
function sizeFacts(label: string): string[] {
  const parts = label ? label.split(' · ') : [];
  return [...parts.filter(p => /line/.test(p)), ...parts.filter(p => !/line/.test(p))];
}

/** `Done (3 tool uses · 1.8k tokens · 4s)` → `Done`, `3 tool uses`, `4s`, `1.8k tokens` (tokens drop first). */
function detailFacts(detail: string): string[] {
  const match = /^(.*?)\s*\((.*)\)\s*$/.exec(detail);
  const parts = match
    ? [match[1]!, ...match[2]!.split(' · ')].filter(Boolean)
    : detail.split(' · ').filter(Boolean);
  return [...parts.filter(p => !/token/.test(p)), ...parts.filter(p => /token/.test(p))];
}

/**
 * Right-side facts that never truncate mid-word: each fact is a flex item of
 * a one-line wrapping box, so the facts that do not fit wrap out of sight,
 * the last (lowest priority) first. The whole set is the tooltip.
 */
function Facts(props: { parts: string[] }) {
  return (
    <Show when={props.parts.length > 0}>
      <span class="doc-facts" title={props.parts.join(' · ')}>
        <For each={props.parts}>
          {(part, i) => <span classList={{ 'doc-fact--sep': i() > 0 }}>{part}</span>}
        </For>
      </span>
    </Show>
  );
}

/** A path or other subject, truncated in the middle: the last segment stays (FEED-65). */
function Subject(props: { text: string; title?: string | undefined; code?: boolean }) {
  const parts = () => {
    const text = props.text;
    const cut = text.lastIndexOf('/', text.length - 2);
    if (props.code || cut <= 0 || cut >= text.length - 1) return { head: '', tail: text };
    return { head: text.slice(0, cut + 1), tail: text.slice(cut + 1) };
  };
  return (
    <span
      class="doc-subject"
      classList={{ 'doc-code': props.code }}
      title={props.title ?? props.text}
    >
      <Show when={parts().head}>
        <span class="doc-head">{parts().head}</span>
      </Show>
      <span class="doc-tail" classList={{ 'doc-head': !parts().head }}>
        {parts().tail}
      </span>
    </span>
  );
}

/** The disclosure chevron of groups and answered questions. */
function Chevron(props: { open: boolean }) {
  return (
    <svg
      class="doc-chevron"
      width="10"
      height="10"
      viewBox="0 0 10 10"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
      style={{ transform: props.open ? 'rotate(90deg)' : undefined }}
    >
      <path d="M3.5 2l3 3-3 3" />
    </svg>
  );
}

/** `… +N lines` / `less`: toggles the item's full text (FST-12). */
function MoreToggle(props: { item: FeedItem; expansion: Expansion; count?: number }) {
  const count = () => props.count ?? props.item.moreLines;
  return (
    <Show when={count() > 0 || props.expansion.isFull(props.item.id)}>
      <button
        type="button"
        class="doc-more"
        aria-expanded={props.expansion.isFull(props.item.id)}
        onClick={event => {
          event.stopPropagation();
          props.expansion.toggleFull(props.item.id);
        }}
      >
        {props.expansion.isFull(props.item.id) ? 'less' : `… +${count()} lines`}
      </button>
    </Show>
  );
}

/** The inline (narrow) form of the margin label: role word / name and time. */
function InlineLabel(props: { item: FeedItem }) {
  return (
    <span class="doc-inline-label" data-testid="doc-inline-label">
      <Label item={props.item} inline />
    </span>
  );
}

function Label(props: { item: FeedItem; inline?: boolean }) {
  const author = () => props.item.author;
  const color = () =>
    props.item.kind === 'question' ? 'var(--text-primary)' : authorColor(author());
  const human = () => isHuman(author()) && props.item.kind !== 'question';
  return (
    <>
      <span
        class={human() ? undefined : 'doc-role'}
        style={{
          color: color(),
          ...(human()
            ? {
                'font-size': '12px',
                'line-height': '14px',
                'font-weight': '600',
                overflow: 'hidden',
                'text-overflow': 'ellipsis',
                'max-width': '100%',
              }
            : {}),
        }}
        title={[author().name, author().id, timeOf(props.item.startMs)].filter(Boolean).join('\n')}
      >
        {roleWord(author(), props.item.kind)}
      </span>
      <Show when={timeOf(props.item.startMs)}>
        {time => <span class="doc-time">{time()}</span>}
      </Show>
    </>
  );
}

/** Copies a row's text (the hover / focus action, FEED-46). */
function CopyAction(props: { text: string }) {
  return (
    <button
      type="button"
      class="doc-action"
      aria-label="Copy"
      title="Copy"
      onClick={() => void navigator.clipboard?.writeText(props.text).catch(() => undefined)}
    >
      <svg
        width="14"
        height="14"
        viewBox="0 0 14 14"
        fill="none"
        stroke="currentColor"
        stroke-width="1.3"
        aria-hidden="true"
      >
        <rect x="4.5" y="4.5" width="7" height="7" rx="1.2" />
        <path d="M9.5 4.5V3.2c0-.66-.54-1.2-1.2-1.2H3.2C2.54 2 2 2.54 2 3.2v5.1c0 .66.54 1.2 1.2 1.2h1.3" />
      </svg>
    </button>
  );
}

/** A line that markdown treats as a block of its own (list, heading, quote, table, fence, code, bullet). */
const BLOCK_LINE = /^(?:\s{4,}|\s*(?:[-*+•]\s|\d+[.)]\s|#{1,6}\s|>|\||```|~~~))/;

/**
 * Reflows hard-wrapped prose (recorders keep the agent's ~70-column line
 * breaks, and the renderer's `breaks: true` would keep every one of them):
 * a plain line joins the previous plain line when that one is long enough to
 * have been wrapped (≥ 50 characters). Short lines, lists, headings, quotes,
 * tables and code keep their breaks; nothing is dropped.
 */
function reflow(text: string): string {
  const out: string[] = [];
  let fenced = false;
  let prevPlain = false;
  for (const line of text.split('\n')) {
    const fence = /^\s*(?:```|~~~)/.test(line);
    if (fence) fenced = !fenced;
    const plain = !fenced && !fence && line.trim() !== '' && !BLOCK_LINE.test(line);
    const last = out.length - 1;
    if (plain && prevPlain && last >= 0 && out[last]!.trimEnd().length >= 50) {
      out[last] = `${out[last]!.trimEnd()} ${line.trim()}`;
    } else {
      out.push(line);
    }
    prevPlain = plain;
  }
  return out.join('\n');
}

function Markdown(props: { text: string; class?: string }) {
  const html = createMemo(() => renderMarkdownToSafeHtml(reflow(props.text)));
  return <div class={`doc-prose ${props.class ?? ''}`} innerHTML={html()} />;
}

/** FST-C-3: at most 3 output lines at Summary/Default; the rest folds into `… +N lines`. */
const FOOTNOTE_LINES = 3;

const EXIT_LINE = /^\s*(?:Exit code|Process exited with code) -?\d+\s*$/;

/** The item's shown lines without the `Exit code N` line: the header says it (FEED-23). */
function withoutExitLine(item: FeedItem, expansion: Expansion) {
  const shown = shownLines(item, expansion);
  if (item.exitCode === undefined || !shown.lines.some(line => EXIT_LINE.test(line))) return shown;
  const keep = shown.lines.map(line => !EXIT_LINE.test(line));
  return {
    lines: shown.lines.filter((_, i) => keep[i]),
    stderr: shown.stderr.filter((_, i) => keep[i]),
    more: shown.more,
  };
}

function clamped(item: FeedItem, expansion: Expansion, verbosity: number) {
  const shown = withoutExitLine(item, expansion);
  if (expansion.isFull(item.id) || verbosity > 1 || shown.lines.length <= FOOTNOTE_LINES) {
    return shown;
  }
  return {
    lines: shown.lines.slice(0, FOOTNOTE_LINES),
    stderr: shown.stderr.slice(0, FOOTNOTE_LINES),
    more: shown.more + shown.lines.length - FOOTNOTE_LINES,
  };
}

function Output(props: { item: FeedItem; expansion: Expansion; verbosity: number }) {
  const shown = () => clamped(props.item, props.expansion, props.verbosity);
  return (
    <Show when={shown().lines.length > 0}>
      <div
        class="doc-output"
        classList={{ 'doc-output--full': props.expansion.isFull(props.item.id) }}
      >
        <For each={shown().lines}>
          {(line, i) => (
            <div
              classList={{ 'doc-out-line--err': shown().stderr[i()] === true }}
              title={line.length > 60 ? line : undefined}
            >
              {line || ' '}
            </div>
          )}
        </For>
      </div>
    </Show>
  );
}

// =============================================================================
// Bodies per kind
// =============================================================================

interface BodyProps {
  item: FeedItem;
  ctx: RowCtx;
  /** Show the inline (narrow) author label before the first line. */
  label: boolean;
}

function MessageBody(props: BodyProps) {
  const text = () => {
    const item = props.item;
    if (item.moreLines > 0 && !props.ctx.expansion.isFull(item.id)) {
      return item.outputLines.join('\n');
    }
    return item.text || item.allLines.join('\n');
  };
  return (
    <div>
      <span class="doc-spacer" aria-hidden="true" />
      <Show when={props.label}>
        <InlineLabel item={props.item} />
      </Show>
      <Show when={props.item.kind === 'completed'}>
        <span class="doc-float" data-testid="doc-done">
          <svg
            width="14"
            height="14"
            viewBox="0 0 14 14"
            fill="none"
            stroke="var(--status-success)"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M2.5 7.5l3 3 6-7" />
          </svg>
          <Show when={!/^\s*(?:done|completed)\b/i.test(props.item.text)}>
            <span class="text-[12px] font-semibold text-secondary">Done</span>
          </Show>
        </span>
      </Show>
      <Markdown text={text()} />
      <Show when={props.item.moreLines > 0}>
        <MoreToggle item={props.item} expansion={props.ctx.expansion} />
      </Show>
    </div>
  );
}

function UserBody(props: BodyProps) {
  const author = () => props.item.author;
  return (
    <div
      class="doc-quote"
      style={{
        '--doc-author': authorColor(author()),
        background: `color-mix(in oklch, ${authorColor(author())} 5%, transparent)`,
      }}
    >
      <span class="doc-spacer" aria-hidden="true" />
      <Show when={props.label}>
        <InlineLabel item={props.item} />
      </Show>
      <Markdown text={props.item.text || props.item.allLines.join('\n')} />
    </div>
  );
}

function ThoughtBody(props: BodyProps) {
  const ex = () => props.ctx.expansion;
  const stub = () => props.ctx.verbosity <= 1;
  const first = () => (props.item.allLines.find(line => line.trim()) ?? '').trim();
  const rest = () => Math.max(0, props.item.allLines.length - 1);
  const body = () => (stub() ? props.item.allLines : shownLines(props.item, ex()).lines);
  const open = () => (stub() ? ex().isFull(props.item.id) : true);
  return (
    <>
      <div class="doc-line doc-line--quiet doc-thought">
        <Show when={props.label}>
          <InlineLabel item={props.item} />
        </Show>
        <Glyph kind="thought" />
        <span class="min-w-0 flex-1 truncate" title={stub() ? props.item.text : undefined}>
          <Show when={!open()} fallback={<span class="text-secondary">thinking</span>}>
            <span class="text-secondary">thinking: </span>
            {first()}
          </Show>
        </span>
        <Show when={stub()} fallback={<MoreToggle item={props.item} expansion={ex()} />}>
          <MoreToggle item={props.item} expansion={ex()} count={rest()} />
        </Show>
      </div>
      <Show when={open() && (stub() ? rest() > 0 : body().length > 0)}>
        <div class="doc-thought-body">{body().join('\n')}</div>
      </Show>
    </>
  );
}

/** Tool, command, technical, other: one footnote line and its clamped output. */
function WorkBody(props: BodyProps) {
  const item = () => props.item;
  const failed = () =>
    item().state === 'failed' ||
    item().failed > 0 ||
    (item().exitCode !== undefined && item().exitCode !== 0);
  const isCommand = () => isShell(item());
  const subject = () => (isCommand() ? item().command || item().subject : item().subject);
  const facts = () => (isCommand() ? sizeFacts(item().sizeLabel) : detailFacts(item().detail));
  return (
    <>
      <div class="doc-line" classList={{ 'doc-line--failed': failed() }}>
        <Show when={props.label}>
          <InlineLabel item={item()} />
        </Show>
        <Glyph kind={stateGlyph(item())} />
        <Show
          when={isCommand()}
          fallback={<span class="doc-verb">{item().verb || item().title}</span>}
        >
          <span class="doc-code doc-verb" aria-label="Command">
            $
          </span>
        </Show>
        <Show when={subject()}>
          <Subject text={subject()} title={item().fullPath ?? subject()} code={isCommand()} />
        </Show>
        <span class="doc-detail">
          <Facts parts={facts()} />
          <Show when={failed() && item().exitCode !== undefined && item().exitCode !== 0}>
            <span class="doc-flag" style={{ color: 'var(--status-error)' }}>
              exit {item().exitCode}
            </span>
          </Show>
          <Show when={failed() && item().exitCode === undefined}>
            <span class="doc-flag" style={{ color: 'var(--status-error)' }}>
              failed
            </span>
          </Show>
          <MoreToggle
            item={item()}
            expansion={props.ctx.expansion}
            count={clamped(item(), props.ctx.expansion, props.ctx.verbosity).more}
          />
        </span>
      </div>
      <Output item={item()} expansion={props.ctx.expansion} verbosity={props.ctx.verbosity} />
    </>
  );
}

function TechnicalBody(props: BodyProps) {
  return (
    <div class="doc-line doc-line--quiet" style={{ 'min-height': '18px', 'line-height': '18px' }}>
      <Glyph kind="tech" />
      <span
        class="doc-code min-w-0 flex-1 truncate"
        title={`${props.item.rawTitle} ${props.item.detail}`}
      >
        {props.item.title}
        <Show when={props.item.detail}>
          <span> · {props.item.detail}</span>
        </Show>
      </span>
    </div>
  );
}

const IN_PLACE_EDIT = /^(?:edit|multiedit|str_replace\w*|notebookedit)$/i;

function EditBody(props: BodyProps) {
  const item = () => props.item;
  const ex = () => props.ctx.expansion;
  const diff = () => item().diff;
  const lines = () => diff()?.lines ?? [];
  const limit = 12;
  const showDiff = () => props.ctx.verbosity >= 2 && lines().length > 0;
  const shown = () => (ex().isFull(item().id) ? lines() : lines().slice(0, limit));
  const failed = () => item().state === 'failed';
  /** `Created` / `Deleted` for a whole-file write; an in-place edit keeps its own verb. */
  const verb = () => {
    const own = item().verb || 'Edit';
    if (IN_PLACE_EDIT.test(own)) return own;
    if (diff()?.change === 'added') return 'Created';
    if (diff()?.change === 'deleted') return 'Deleted';
    return own;
  };
  return (
    <>
      <div class="doc-line" classList={{ 'doc-line--failed': failed() }}>
        <Show when={props.label}>
          <InlineLabel item={item()} />
        </Show>
        <Show when={failed() || item().state === 'running'} fallback={<Glyph kind="edit" />}>
          <Glyph kind={stateGlyph(item())} />
        </Show>
        <span class="doc-verb">{verb()}</span>
        <Subject text={diff()?.path ?? item().subject} title={item().fullPath} />
        <span class="doc-detail">
          <Show
            when={diff()}
            fallback={
              <Show when={item().detail}>
                <span>{item().detail}</span>
              </Show>
            }
          >
            {d => (
              <span title={`${d().added} added, ${d().removed} removed`}>
                <span class="doc-add">+{d().added}</span>
                <Show when={d().change !== 'added'}>
                  {' '}
                  <span class="doc-del">−{d().removed}</span>
                </Show>
              </span>
            )}
          </Show>
          <Show when={showDiff() && lines().length > limit}>
            <MoreToggle item={item()} expansion={ex()} count={lines().length - limit} />
          </Show>
        </span>
      </div>
      <Show when={showDiff()}>
        <div class="doc-diff" aria-label={`Diff of ${diff()?.path ?? ''}`}>
          <For each={shown()}>
            {line => (
              <div
                classList={{
                  'doc-diff-add': line.type === '+',
                  'doc-diff-del': line.type === '-',
                  'doc-diff-ctx': line.type === ' ',
                }}
              >
                <span class="doc-diff-sign">{line.type === '-' ? '−' : line.type}</span>
                {line.text}
              </div>
            )}
          </For>
        </div>
      </Show>
    </>
  );
}

function GroupBody(props: BodyProps) {
  const item = () => props.item;
  const ex = () => props.ctx.expansion;
  const open = () => ex().isExpanded(item().id);
  const seconds = () => item().durationMs / 1000;
  return (
    <>
      <button
        type="button"
        class="doc-expander doc-line"
        classList={{ 'doc-line--failed': item().failed > 0 }}
        aria-expanded={open()}
        onClick={() => ex().toggle(item().id)}
      >
        <Show when={props.label}>
          <InlineLabel item={item()} />
        </Show>
        <Glyph kind={stateGlyph(item())} />
        <span class="doc-verb">{item().verb || item().title}</span>
        <Show when={item().subject}>
          <span class="min-w-0 shrink-[3] truncate" title={item().subject}>
            {item().subject}
          </span>
        </Show>
        <span class="doc-detail">
          <Show when={item().failed > 0}>
            <span style={{ color: 'var(--status-error)' }}>{item().failed} failed</span>
          </Show>
          <Show when={seconds() >= 1}>
            <span>
              {seconds() < 60 ? `${seconds().toFixed(1)} s` : `${Math.round(seconds() / 60)} min`}
            </span>
          </Show>
          <Chevron open={open()} />
        </span>
      </button>
      <Show when={open()}>
        <div class="doc-children">
          <For each={item().children}>{child => <Row item={child} ctx={props.ctx} nested />}</For>
        </div>
      </Show>
    </>
  );
}

function SubagentBody(props: BodyProps) {
  const item = () => props.item;
  const ex = () => props.ctx.expansion;
  const failed = () => item().state === 'failed';
  const report = () => shownLines(item(), ex()).lines.join('\n');
  return (
    <>
      <div class="doc-line" classList={{ 'doc-line--failed': failed() }}>
        <Show when={props.label}>
          <InlineLabel item={item()} />
        </Show>
        <Show when={item().state === 'ok'} fallback={<Glyph kind={stateGlyph(item())} />}>
          <Glyph kind="agent" />
        </Show>
        <span
          class="doc-verb doc-verb--name"
          style={{ color: authorColor(item().author) }}
          title={item().subagentName ?? item().author.name}
        >
          {item().subagentName ?? item().author.name}
        </span>
        <span class="doc-detail" style={failed() ? { color: 'var(--status-error)' } : {}}>
          <Facts parts={detailFacts(item().detail)} />
          <MoreToggle item={item()} expansion={ex()} />
          <Show when={item().children.length > 0}>
            <button
              type="button"
              class="doc-more"
              aria-expanded={ex().isExpanded(item().id)}
              onClick={() => ex().toggle(item().id)}
            >
              {ex().isExpanded(item().id) ? 'hide steps' : `${item().children.length} steps`}
            </button>
          </Show>
        </span>
      </div>
      <Show when={report()}>
        <div
          class="doc-report mb-0.5 ml-[7px] pl-[13px]"
          style={{
            'border-left': `1px solid color-mix(in oklch, ${authorColor(item().author)} 45%, transparent)`,
          }}
        >
          <Markdown text={report()} class="doc-prose--report" />
        </div>
      </Show>
      <Show when={item().children.length > 0 && ex().isExpanded(item().id)}>
        <div class="doc-children">
          <For each={item().children}>{child => <Row item={child} ctx={props.ctx} nested />}</For>
        </div>
      </Show>
    </>
  );
}

function QuestionBody(props: BodyProps) {
  const item = () => props.item;
  const q = () => item().question;
  const ex = () => props.ctx.expansion;
  const prompt = () => q()?.prompt || item().text || item().title;
  return (
    <Show
      when={!q()?.answered}
      fallback={
        <>
          <button
            type="button"
            class="doc-expander doc-line"
            aria-expanded={ex().isExpanded(item().id)}
            onClick={() => ex().toggle(item().id)}
          >
            <Show when={props.label}>
              <InlineLabel item={item()} />
            </Show>
            <Glyph kind="ok" />
            <span class="doc-verb">Answered:</span>
            <span
              class="min-w-0 truncate font-medium"
              style={{
                color: q()?.answeredBy ? authorColor(q()!.answeredBy!) : 'var(--text-primary)',
              }}
              title={q()?.answeredBy?.name}
            >
              {q()?.answer || '(resumed)'}
            </span>
            <span class="min-w-0 flex-1 truncate" title={prompt()}>
              · {prompt()}
            </span>
            <Chevron open={ex().isExpanded(item().id)} />
          </button>
          <Show when={ex().isExpanded(item().id)}>
            <div class="doc-children text-[13px] text-secondary">
              <Markdown text={prompt()} class="doc-prose--report" />
              <For each={q()?.choices ?? []}>
                {choice => (
                  <div>
                    · {choice.label}
                    <Show when={choice.description}> — {choice.description}</Show>
                  </div>
                )}
              </For>
              <Show when={q()?.answeredBy}>{by => <div>Answered by {by().name}</div>}</Show>
            </div>
          </Show>
        </>
      }
    >
      <div class="doc-question" style={{ '--doc-first-line': '20px' }}>
        <div class="flex items-center gap-2 text-[11px] leading-[20px]">
          <Show when={props.label}>
            <span class="doc-role doc-box-label inline-flex items-center gap-1.5 text-primary">
              <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
                <path d="M5 0.5 9.5 5 5 9.5 0.5 5Z" fill="var(--proto-question)" />
              </svg>
              Question
            </span>
          </Show>
          <span class="text-[12px] text-secondary">
            {q()?.questionKind === 'confirmation' ? 'Approval needed' : 'Waiting for your answer'}
          </span>
        </div>
        <Markdown text={prompt()} class="doc-prose--report" />
        <Show when={(q()?.choices.length ?? 0) > 0}>
          <div class="mt-2 flex flex-wrap gap-2">
            <For each={q()?.choices ?? []}>
              {choice => (
                <button type="button" class="doc-choice" title={choice.description}>
                  {choice.label}
                  <Show when={choice.recommended}>
                    <span class="ml-1.5 text-[11px] text-secondary">(recommended)</span>
                  </Show>
                </button>
              )}
            </For>
          </div>
        </Show>
        <Show when={q()?.questionKind === 'free_form' || (q()?.choices.length ?? 0) === 0}>
          <div class="mt-2 flex gap-2">
            <input
              class="doc-input min-w-0 flex-1"
              placeholder="Type an answer…"
              aria-label="Answer"
            />
            <button type="button" class="doc-choice">
              Send
            </button>
          </div>
        </Show>
      </div>
    </Show>
  );
}

function HiddenBody(props: BodyProps) {
  const item = () => props.item;
  const ex = () => props.ctx.expansion;
  const count = () => item().hiddenCount ?? item().children.length;
  return (
    <>
      <button
        type="button"
        class="doc-hidden"
        aria-expanded={ex().isExpanded(item().id)}
        aria-label={`${count()} hidden events: ${ex().isExpanded(item().id) ? 'hide' : 'show'}`}
        onClick={() => ex().toggle(item().id)}
      >
        <span class="doc-hidden-inline">· {count()} hidden ·</span>
        <span class="doc-hairline" />
      </button>
      <Show when={ex().isExpanded(item().id)}>
        <div class="doc-children">
          <For each={item().children}>{child => <Row item={child} ctx={props.ctx} nested />}</For>
        </div>
      </Show>
    </>
  );
}

// =============================================================================
// Rows
// =============================================================================

/** The first line's height per kind: the corner's and the inline label's box. */
function firstLine(item: FeedItem): number {
  switch (item.kind) {
    case 'message':
    case 'completed':
    case 'user':
      return 22.5;
    case 'technical':
      return 18;
    case 'hidden':
      return 16;
    default:
      return 20;
  }
}

function copyText(item: FeedItem): string {
  if (item.kind === 'command') return item.command || item.subject;
  return item.text || item.allLines.join('\n') || item.title;
}

function Body(props: BodyProps) {
  return (
    <Switch fallback={<WorkBody {...props} />}>
      <Match when={props.item.kind === 'message' || props.item.kind === 'completed'}>
        <MessageBody {...props} />
      </Match>
      <Match when={props.item.kind === 'user'}>
        <UserBody {...props} />
      </Match>
      <Match when={props.item.kind === 'thought'}>
        <ThoughtBody {...props} />
      </Match>
      <Match when={props.item.kind === 'edit'}>
        <EditBody {...props} />
      </Match>
      <Match when={props.item.kind === 'group' || props.item.kind === 'summary'}>
        <GroupBody {...props} />
      </Match>
      <Match when={props.item.kind === 'subagent'}>
        <SubagentBody {...props} />
      </Match>
      <Match when={props.item.kind === 'question'}>
        <QuestionBody {...props} />
      </Match>
      <Match when={props.item.kind === 'hidden'}>
        <HiddenBody {...props} />
      </Match>
      <Match when={props.item.kind === 'technical'}>
        <TechnicalBody {...props} />
      </Match>
    </Switch>
  );
}

function Row(props: { item: FeedItem; ctx: RowCtx; nested?: boolean; gap?: number }) {
  const item = () => props.item;
  const labelled = () =>
    !props.nested &&
    item().kind !== 'hidden' &&
    item().author.role !== 'system' &&
    (item().authorChange || item().kind === 'question');
  const human = () => isHuman(item().author);
  const corner = () => item().showMark || human();
  const style = (): JSX.CSSProperties => ({
    '--doc-first-line': `${firstLine(item())}px`,
    ...(props.gap !== undefined ? { 'margin-top': `${props.gap}px` } : {}),
  });
  const hiddenMarker = () => item().kind === 'hidden' && item().marker === false;
  return (
    <Show
      when={!hiddenMarker()}
      fallback={<div data-row-kind={item().kind} data-row-id={item().id} hidden />}
    >
      <div
        data-row-kind={item().kind}
        data-row-id={item().id}
        data-author={item().author.role}
        data-state={item().state}
        class="doc-row"
        classList={{ 'doc-row--top': !props.nested }}
        style={style()}
      >
        <Show when={!props.nested}>
          <div class="doc-margin" aria-hidden={item().kind === 'hidden' ? undefined : 'true'}>
            <Show when={item().kind === 'hidden'}>
              <span class="doc-margin-note">
                · {item().hiddenCount ?? item().children.length} ·
              </span>
            </Show>
            <Show when={labelled()}>
              <Label item={item()} />
            </Show>
          </div>
        </Show>
        <div class="doc-body min-w-0">
          <Body item={item()} ctx={props.ctx} label={labelled()} />
        </div>
        <Show when={!props.nested && item().kind !== 'hidden' && item().kind !== 'technical'}>
          <div
            class="doc-corner"
            style={
              item().kind === 'question' && !item().question?.answered
                ? { top: '9px', right: '9px' }
                : {}
            }
          >
            <Show when={corner()}>
              <span class="doc-mark inline-flex">
                <AuthorMark author={item().author} model={item().model} />
              </span>
            </Show>
            <CopyAction text={copyText(item())} />
          </div>
        </Show>
      </div>
    </Show>
  );
}

/** Style C (FST-C): the renderer. */
export function DocumentFeed(props: FeedRendererProps) {
  const ctx: RowCtx = {
    get expansion() {
      return props.expansion;
    },
    get verbosity() {
      return Number(props.verbosity);
    },
  };
  /** FEED-61: 2–4 px within a run, 10 px on an author change; hidden markers 2 px. */
  const gapOf = (index: number): number => {
    if (index === 0) return 0;
    const item = props.items[index]!;
    if (item.kind === 'hidden' || item.kind === 'technical') return 2;
    const prev = props.items[index - 1]!;
    if (item.authorChange && item.author.role !== 'system') return 10;
    if (prev.kind === 'user' || item.kind === 'question') return 10;
    // Footnotes sit tight under the paragraph they follow (FST-C-3); a paragraph after work gets 4 px.
    const prose = (kind: FeedItem['kind']) => kind === 'message' || kind === 'completed';
    return prose(item.kind) ? 4 : 2;
  };
  return (
    <div class="doc-feed px-3 py-2" data-testid="proto-document">
      <For each={props.items}>
        {(item, index) => <Row item={item} ctx={ctx} gap={gapOf(index())} />}
      </For>
    </div>
  );
}
