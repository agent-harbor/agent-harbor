/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feed style `document` — Document (style C, FST-C) (specs/Design-System/WebUI/feed-styles.md §4).
 *
 * A prose-first document. The agent's messages read as paragraphs
 * (15 px / 22.5 px, ≤ 29 em), tool work becomes footnote lines (13 px / 20 px)
 * under the paragraph they follow, outputs 12 px mono / 16 px on a quiet
 * rail. Failures switch the line to `--text-primary` with the error glyph
 * and `exit N`.
 *
 * The margin (FST-C-1, FST-C-8, round 3): every top-level entry is a grid
 * of [margin | body]. The margin holds the author label of a run's first
 * entry and every entry's time at its first line (FST-21/22: the newest
 * always, the others on hover / focus, in a slot that exists at rest; a
 * labelled entry's time takes the label's place while revealed).
 * Members of a group / sub-agent / hidden run put their time in the same
 * margin column (absolutely positioned against the entry, so they keep
 * their vertical place). At ≥ 560 px the margin is 88 px; below (the page
 * at 1280), it narrows to a 56 px time gutter and the author label becomes
 * a byline of its own above the run (FST-C-10: it never crowds the first
 * line).
 *
 * The slot (FST-6, FST-9, FST-24): the right end of every entry's first
 * line is a 24 px slot. At rest it holds the model mark / person mark (the
 * run's first entry); on hover or focus, and while the entry is open, the
 * disclosure takes it (the ladder rest → open → details → raw). A footnote
 * line is also a click target for the same step. Levels 1–3 open under the
 * line as one unit on the footnote's rail (FST-C-9, FST-26).
 * Renderer contract: styles.ts.
 */

import { For, Match, Show, Switch, createMemo, type JSX } from 'solid-js';

import { tokenizeCommand } from '@agent-harbor/webui-shared/utils/commandSyntaxHighlight';

import { renderMarkdownToSafeHtml } from '../../../components/markdown/render-markdown';

import './Document.css';
import { FeedDisclosure, FeedLadder, feedRowProps, nextLevel } from './FeedLadder';
import { FeedTime } from './FeedTime';
import { ModelMark, PersonMark, authorColor, authorTint, modelTier } from './marks';
import {
  exactBytes,
  formatBytes,
  newestItemId,
  type FeedAuthor,
  type FeedItem,
  type FeedPipeline,
} from './model';
import type { FeedRendererProps } from './styles';
import { shownLines, type Expansion } from './useExpansion';

// =============================================================================
// Small pieces
// =============================================================================

interface RowCtx {
  expansion: Expansion;
  verbosity: number;
  /** `newestItemId(items)`: the row whose time is always shown (FST-21). */
  newestId: string;
  onOpenInRawLlm?: ((atMs: number) => void) | undefined;
}

/** The run label's text (FST-C-1): one style for roles and names; the tooltip has the identity. */
function labelText(author: FeedAuthor, kind: FeedItem['kind']): string {
  if (kind === 'question') return 'Question';
  switch (author.role) {
    case 'agent':
      return 'Agent';
    case 'subagent':
      return 'Sub-agent';
    case 'self':
      return 'You';
    case 'operator':
      return author.name;
    default:
      return '';
  }
}

const isHuman = (author: FeedAuthor) => author.role === 'self' || author.role === 'operator';

/** Prose kinds: the slot floats into the first line of a paragraph instead of ending a flex line. */
const isProse = (item: FeedItem) =>
  item.kind === 'message' ||
  item.kind === 'completed' ||
  item.kind === 'user' ||
  (item.kind === 'question' && !item.question?.answered);

type GlyphKind =
  | 'ok'
  | 'failed'
  | 'running'
  | 'read'
  | 'search'
  | 'command'
  | 'edit'
  | 'tool'
  | 'group'
  | 'thought'
  | 'agent'
  | 'tech';

/** 14 px line icons, 1.3 px strokes in the line's colour (no emoji): what a footnote did. */
const GLYPH_PATHS: Record<Exclude<GlyphKind, 'running' | 'tech'>, string> = {
  ok: 'M3.5 7.2l2.3 2.3 4.7-5',
  failed: 'M4.5 4.5l5 5M9.5 4.5l-5 5',
  read: 'M4 2h4.2L11 4.8V12H4zM8 2v3h3M5.8 7.5h3.4M5.8 9.5h3.4',
  search: 'M6.2 2.6a3.6 3.6 0 1 1 0 7.2 3.6 3.6 0 0 1 0-7.2zM8.8 8.8l2.7 2.7',
  command: 'M2.5 4.2 5.3 7l-2.8 2.8M7 10.5h4.5',
  edit: 'M2.5 11.5l.6-2.6 6.3-6.3 2 2-6.3 6.3zM8.4 3.6l2 2',
  tool: 'M8.6 2.4a3 3 0 0 0-2.9 3.9L2.6 9.4a1.2 1.2 0 0 0 1.7 1.7l3.1-3.1a3 3 0 0 0 3.9-2.9l-1.7 1-1.4-.4-.4-1.4z',
  group: 'M3 4h8M3 7h8M3 10h5',
  thought:
    'M7 2.5v2M7 9.5v2M2.5 7h2M9.5 7h2M3.9 3.9l1.3 1.3M8.8 8.8l1.3 1.3M10.1 3.9 8.8 5.2M5.2 8.8l-1.3 1.3',
  agent: 'M4 2.5v5a2 2 0 0 0 2 2h4.5M8.5 7.5l2 2-2 2',
};

/** A footnote's icon (FST-C-3), in the line's colour; failures in the error colour. */
function Glyph(props: { kind: GlyphKind }) {
  return (
    <span class="doc-glyph" data-glyph={props.kind} aria-hidden="true">
      <Switch
        fallback={
          <svg
            width="14"
            height="14"
            viewBox="0 0 14 14"
            fill="none"
            stroke="currentColor"
            stroke-width="1.3"
            stroke-linecap="round"
            stroke-linejoin="round"
          >
            <path d={GLYPH_PATHS[props.kind as keyof typeof GLYPH_PATHS]} />
          </svg>
        }
      >
        <Match when={props.kind === 'running'}>
          <svg
            class="doc-running"
            width="14"
            height="14"
            viewBox="0 0 14 14"
            fill="none"
            stroke="currentColor"
            stroke-width="1.6"
          >
            <circle cx="7" cy="7" r="4" stroke-dasharray="18 7" stroke-linecap="round" />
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

/** A footnote's icon: its failure or run state first, else what it did. */
function workGlyph(item: FeedItem): GlyphKind {
  if (item.state === 'running') return 'running';
  if (item.state === 'failed' || item.failed > 0 || (item.exitCode ?? 0) !== 0) return 'failed';
  if (item.kind === 'group' || item.kind === 'summary') return 'group';
  if (item.kind === 'subagent') return 'agent';
  if (item.kind === 'edit') return 'edit';
  if (isShell(item)) return 'command';
  if (item.category === 'read') return 'read';
  if (item.category === 'search') return 'search';
  return 'tool';
}

/** Shell tools a model may call instead of a `command` (one grammar for both, FEED-23). */
const SHELL_TOOL =
  /^(?:bash|shell|sh|exec|exec_command|local_shell|run_shell_command|run_terminal_cmd)$/i;

function isShell(item: FeedItem): boolean {
  return (
    item.kind === 'command' || (item.kind === 'tool' && SHELL_TOOL.test(item.tool ?? item.verb))
  );
}

function isFailed(item: FeedItem): boolean {
  return (
    item.state === 'failed' ||
    item.failed > 0 ||
    (item.exitCode !== undefined && item.exitCode !== 0)
  );
}

/** `62 B · 2 lines` → the facts in priority order: lines before bytes. */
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

const squash = (text: string) => text.replace(/\s+/g, ' ').trim().toLowerCase();

/**
 * FST-C-10: a failed call says its error once. The result line keeps the
 * facts that are not the error itself (the error is in the output below, or
 * in `failed` / `exit N`).
 */
function withoutError(item: FeedItem, parts: string[]): string[] {
  if (!isFailed(item)) return parts;
  const said = squash(`${item.output}\n${item.allLines.join('\n')}`);
  return parts.filter(part => {
    const p = squash(part);
    if (/^(?:error|failed|failure)\b/.test(p)) return false;
    return !(p.length > 8 && said.includes(p.replace(/^error:\s*/, '')));
  });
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

/**
 * A pipeline / chain at rest (FST-27): one line in production's inline
 * grammar — each stage's command name in its status colour, the operators in
 * the pipe colour, the bytes on each pipe (exact count in the tooltip).
 */
function InlinePipeline(props: { pipeline: FeedPipeline; command: string }) {
  return (
    <span class="doc-subject doc-code doc-pipe-line" title={props.command}>
      <span class="doc-head">
        <For each={props.pipeline.stages}>
          {(stage, i) => {
            const before = () => props.pipeline.stages[i() - 1];
            return (
              <>
                <Show when={stage.op}>
                  {' '}
                  <span class="doc-pipe-op">{stage.op}</span>
                  <Show when={stage.op === '|' && before()?.outputBytes}>
                    {bytes => (
                      <span
                        class="doc-pipe-bytes"
                        title={`${exactBytes(bytes())} through the pipe`}
                      >
                        {formatBytes(bytes())}
                      </span>
                    )}
                  </Show>{' '}
                </Show>
                <span
                  data-status={stage.status}
                  classList={{ 'doc-pipe-skipped': stage.skipped }}
                  data-testid="doc-pipe-stage"
                >
                  {tokenizeCommand(stage.command).map(token =>
                    token.type === 'command' ? (
                      <span class={`doc-pipe-cmd fd-cmd-${stage.status}`}>{token.value}</span>
                    ) : (
                      token.value
                    ),
                  )}
                </span>
              </>
            );
          }}
        </For>
      </span>
    </span>
  );
}

/** `… +N lines` / `less` under prose (FST-12); footnote lines say it as text (the line steps). */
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
        {props.expansion.isFull(props.item.id) ? 'Show less' : `… +${count()} lines`}
      </button>
    </Show>
  );
}

/**
 * The run label (FST-C-1): a 12 px chip in the author's colour on a quiet
 * tint of it. `spacer` renders the same chip invisibly in the first line,
 * the place the sticky label covers at the run's start in the narrow column.
 */
function AuthorLabel(props: { item: FeedItem; spacer?: boolean }) {
  const author = () => props.item.author;
  const question = () => props.item.kind === 'question';
  const tooltip = () =>
    [
      author().name,
      author().id,
      author().role === 'subagent' ? props.item.subagentName : '',
      props.item.model ? `${props.item.model.friendly} (${props.item.model.id})` : '',
    ]
      .filter(Boolean)
      .join('\n');
  return (
    <span
      class="doc-label"
      classList={{ 'doc-label--spacer': props.spacer === true }}
      style={{
        '--doc-author': question() ? 'var(--doc-question-fg)' : authorColor(author()),
      }}
      title={props.spacer ? undefined : tooltip()}
      aria-hidden={props.spacer ? 'true' : undefined}
      data-testid={props.spacer ? undefined : 'doc-label'}
    >
      <span class="doc-label-full">{labelText(author(), props.item.kind)}</span>
      {/* The 88 px margin names an operator by first name (the tooltip has the full name). */}
      <Show when={author().role === 'operator' && props.item.kind !== 'question'}>
        <span class="doc-label-short">{author().name.split(/\s+/)[0] || author().name}</span>
      </Show>
    </span>
  );
}

/** The mark of the run's first entry (FST-6/10): 20 px, a filled tint, the tier ring legible (FST-31). */
function Mark(props: { item: FeedItem }) {
  const author = () => props.item.author;
  const box = {
    width: '20px',
    height: '20px',
    'min-width': '20px',
  };
  return (
    <Switch>
      <Match when={isHuman(author())}>
        <PersonMark
          author={author()}
          style={{
            ...box,
            // Two initials need ≥ 20 px (FST-31); 11 px type, tightened.
            'font-size': '11px',
            'letter-spacing': author().initials.length > 1 ? '-0.03em' : '0',
            'border-color': authorTint(author(), 55),
            background: authorTint(author(), 16),
          }}
        />
      </Match>
      <Match when={props.item.model}>
        {model => (
          <ModelMark
            model={model()}
            author={author()}
            style={{
              ...box,
              // FST-31: the tier ring visible at ≥ 3:1 (the dashed small tier needed it most).
              'border-color': authorTint(author(), modelTier(model().id) === 'small' ? 85 : 55),
              background: 'color-mix(in srgb, var(--text-primary) 6%, transparent)',
              color: 'var(--text-primary)',
            }}
          />
        )}
      </Match>
    </Switch>
  );
}

/**
 * The slot at the right end of an entry's first line: the time (in the
 * margin when there is one, here when the margin is folded), then the mark
 * at rest (the run's first entry) and the disclosure on hover / focus /
 * while open, in one 24 px place.
 */
function Slot(props: { item: FeedItem; ctx: RowCtx; mark: boolean; newest: boolean }) {
  return (
    <span class="doc-slot" classList={{ 'doc-slot--mark': props.mark }}>
      <FeedTime item={props.item} newest={props.newest} class="doc-time" />
      <span class="doc-slot-button">
        <Show when={props.mark}>
          <span class="doc-mark">
            <Mark item={props.item} />
          </span>
        </Show>
        <FeedDisclosure item={props.item} expansion={props.ctx.expansion} class="doc-disclosure">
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
        </FeedDisclosure>
      </span>
    </span>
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

/**
 * FST-C-3: at most 3 output lines at Summary/Default — the document keeps 2,
 * a footnote's teaser (FEED-59); the rest folds into `… +N lines`.
 */
const FOOTNOTE_LINES = 2;

const EXIT_LINE = /^\s*(?:Exit code|Process exited with code) -?\d+\s*$/;

/** The item's shown lines without the `Exit code N` line: the line says it (FEED-23). */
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
  const full = () => props.expansion.isFull(props.item.id);
  const toggle = (event: MouseEvent) => {
    event.stopPropagation();
    props.expansion.toggleFull(props.item.id);
  };
  const last = () => shown().lines.length - 1;
  return (
    <Show when={shown().lines.length > 0}>
      <div
        class="doc-output"
        classList={{ 'doc-output--full': full() }}
        tabindex={full() ? 0 : undefined}
      >
        <For each={shown().lines}>
          {(line, i) => (
            <div
              class="doc-out-line"
              classList={{ 'doc-out-line--err': shown().stderr[i()] === true }}
              title={line.length > 60 ? line : undefined}
            >
              <span class="doc-out-text">{line || ' '}</span>
              {/* FST-12: the clamp says `… +N lines` on the last shown line; a press opens it all (step 1). */}
              <Show when={i() === last() && shown().more > 0}>
                <button
                  type="button"
                  class="doc-more doc-more--output"
                  aria-expanded="false"
                  onClick={toggle}
                >
                  … +{shown().more} lines
                </button>
              </Show>
            </div>
          )}
        </For>
      </div>
      <Show when={full() && props.item.allLines.length > FOOTNOTE_LINES}>
        <button type="button" class="doc-more doc-more--less" aria-expanded="true" onClick={toggle}>
          Show less
        </button>
      </Show>
    </Show>
  );
}

/** `+N lines` inside a footnote line: plain text (the line itself steps to "open"). */
function MoreText(props: { count: number; open: boolean }) {
  return (
    <Show when={props.count > 0 && !props.open}>
      <span class="doc-more-text">+{props.count} lines</span>
    </Show>
  );
}

// =============================================================================
// Bodies per kind
// =============================================================================

interface BodyProps {
  item: FeedItem;
  ctx: RowCtx;
  /** The first line's slot (time, mark / disclosure). */
  slot: JSX.Element;
  /** The run label's place in the first line (the sticky label sits on it at the run's start). */
  lead: JSX.Element;
}

/**
 * A footnote line: a flex line that steps the ladder on click (a mouse
 * convenience; the slot's disclosure is the real button), the slot last.
 */
function Line(props: {
  item: FeedItem;
  ctx: RowCtx;
  slot: JSX.Element;
  lead?: JSX.Element;
  class?: string;
  failed?: boolean;
  children: JSX.Element;
}) {
  const ex = () => props.ctx.expansion;
  return (
    <div
      class={`doc-line ${props.class ?? ''}`}
      classList={{ 'doc-line--failed': props.failed === true }}
      onClick={event => {
        const target = event.target as Element;
        if (target.closest('button, a, input, [data-no-step]')) return;
        if (window.getSelection()?.toString()) return;
        ex().setLevel(props.item.id, nextLevel(props.item, ex().level(props.item.id)));
      }}
    >
      {props.lead}
      {props.children}
      {props.slot}
    </div>
  );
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
    <div class="doc-message">
      {props.slot}
      {props.lead}
      <Show when={props.item.kind === 'completed'}>
        <span class="doc-done" data-testid="doc-done">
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
            <span>Done</span>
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
    <div class="doc-quote" style={{ '--doc-author': authorColor(author()) }}>
      {props.slot}
      {props.lead}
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
      <Line
        item={props.item}
        ctx={props.ctx}
        slot={props.slot}
        lead={props.lead}
        class="doc-line--quiet doc-thought"
      >
        <Glyph kind="thought" />
        <span class="doc-thought-text" title={stub() ? props.item.text : undefined}>
          <span class="doc-thought-label">Thinking</span>
          <Show when={!open()}>
            <span class="doc-thought-first">{first()}</span>
          </Show>
        </span>
        <MoreText
          count={stub() ? rest() : props.item.moreLines}
          open={ex().isFull(props.item.id)}
        />
      </Line>
      <Show when={open() && (stub() ? props.item.allLines.length > 0 : body().length > 0)}>
        <div class="doc-thought-body doc-rail">{body().join('\n')}</div>
      </Show>
    </>
  );
}

/** Tool, command, other: one footnote line and its clamped output. */
function WorkBody(props: BodyProps) {
  const item = () => props.item;
  const failed = () => isFailed(item());
  const isCommand = () => isShell(item());
  const subject = () => (isCommand() ? item().command || item().subject : item().subject);
  const facts = () =>
    withoutError(item(), isCommand() ? sizeFacts(item().sizeLabel) : detailFacts(item().detail));
  return (
    <>
      <Line item={item()} ctx={props.ctx} slot={props.slot} lead={props.lead} failed={failed()}>
        <Glyph kind={workGlyph(item())} />
        <Show when={!isCommand()}>
          <span class="doc-verb">{item().verb || item().title}</span>
        </Show>
        <Show
          when={isCommand() && item().pipeline}
          fallback={
            <Show when={subject()}>
              <Subject text={subject()} title={item().fullPath ?? subject()} code={isCommand()} />
            </Show>
          }
        >
          {pipeline => <InlinePipeline pipeline={pipeline()} command={subject()} />}
        </Show>
        <span class="doc-detail">
          <Facts parts={facts()} />
          <Show when={failed() && item().exitCode !== undefined && item().exitCode !== 0}>
            <span class="doc-flag">exit {item().exitCode}</span>
          </Show>
          <Show when={failed() && item().exitCode === undefined}>
            <span class="doc-flag">failed</span>
          </Show>
        </span>
      </Line>
      <Output item={item()} expansion={props.ctx.expansion} verbosity={props.ctx.verbosity} />
    </>
  );
}

function TechnicalBody(props: BodyProps) {
  return (
    <Line
      item={props.item}
      ctx={props.ctx}
      slot={props.slot}
      lead={props.lead}
      class="doc-line--quiet doc-line--tech"
    >
      <Glyph kind="tech" />
      <span class="doc-tech" title={`${props.item.rawTitle} ${props.item.detail}`}>
        {props.item.title}
        <Show when={props.item.detail}>
          <span class="doc-tech-detail"> · {props.item.detail}</span>
        </Show>
      </span>
    </Line>
  );
}

const IN_PLACE_EDIT = /^(?:edit|multiedit|str_replace\w*|notebookedit)$/i;

function EditBody(props: BodyProps) {
  const item = () => props.item;
  const ex = () => props.ctx.expansion;
  const diff = () => item().diff;
  const lines = () => diff()?.lines ?? [];
  const limit = 12;
  const open = () => ex().isFull(item().id);
  /** Detailed shows the diff clamped (FEED-26); "open" shows it in full at any level. */
  const showDiff = () => lines().length > 0 && (props.ctx.verbosity >= 2 || open());
  const shown = () => (open() ? lines() : lines().slice(0, limit));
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
      <Line item={item()} ctx={props.ctx} slot={props.slot} lead={props.lead} failed={failed()}>
        <Glyph kind={workGlyph(item())} />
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
              <span class="doc-counts" title={`${d().added} added, ${d().removed} removed`}>
                <span class="doc-add">+{d().added}</span>
                <Show when={d().change !== 'added'}>
                  <span class="doc-del">−{d().removed}</span>
                </Show>
              </span>
            )}
          </Show>
          <MoreText count={showDiff() ? lines().length - shown().length : 0} open={open()} />
        </span>
      </Line>
      <Show when={showDiff()}>
        <div class="doc-diff" aria-label={`Diff of ${diff()?.path ?? ''}`} tabindex="0">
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

function Children(props: { item: FeedItem; ctx: RowCtx; class?: string }) {
  return (
    <div class={`doc-children doc-rail ${props.class ?? ''}`}>
      <For each={props.item.children}>{child => <Row item={child} ctx={props.ctx} nested />}</For>
    </div>
  );
}

function formatSeconds(ms: number): string {
  const seconds = ms / 1000;
  return seconds < 60 ? `${seconds.toFixed(1)} s` : `${Math.round(seconds / 60)} min`;
}

function GroupBody(props: BodyProps) {
  const item = () => props.item;
  const open = () => props.ctx.expansion.isExpanded(item().id);
  return (
    <>
      <Line
        item={item()}
        ctx={props.ctx}
        slot={props.slot}
        lead={props.lead}
        failed={item().failed > 0}
      >
        <Glyph kind={workGlyph(item())} />
        <span class="doc-verb">{item().verb || item().title}</span>
        <Show when={item().subject}>
          <span class="doc-group-subject" title={item().subject}>
            {item().subject}
          </span>
        </Show>
        <span class="doc-detail">
          <Show when={item().failed > 0}>
            <span class="doc-flag doc-keep">{item().failed} failed</span>
          </Show>
          {/* A summary's title already says its time ("Worked 3s"). */}
          <Show when={item().durationMs >= 1000 && !/\d\s?(?:ms|s|min|h)\b/.test(item().verb)}>
            <span class="doc-keep">{formatSeconds(item().durationMs)}</span>
          </Show>
        </span>
      </Line>
      <Show when={open()}>
        <Children item={item()} ctx={props.ctx} />
      </Show>
    </>
  );
}

function SubagentBody(props: BodyProps) {
  const item = () => props.item;
  const ex = () => props.ctx.expansion;
  const failed = () => item().state === 'failed';
  const report = () => shownLines(item(), ex()).lines.join('\n');
  const steps = () => item().children.length;
  return (
    <>
      <Line item={item()} ctx={props.ctx} slot={props.slot} lead={props.lead} failed={failed()}>
        <Glyph kind={workGlyph(item())} />
        <span
          class="doc-verb doc-verb--name"
          style={{ color: authorColor(item().author) }}
          title={item().subagentName ?? item().author.name}
        >
          {item().subagentName ?? item().author.name}
        </span>
        <span class="doc-detail" classList={{ 'doc-detail--failed': failed() }}>
          <Facts parts={withoutError(item(), detailFacts(item().detail))} />
          <Show when={steps() > 0 && !ex().isExpanded(item().id)}>
            <span class="doc-more-text">{steps()} steps</span>
          </Show>
          <MoreText count={item().moreLines} open={ex().isFull(item().id)} />
        </span>
      </Line>
      <Show when={report()}>
        <div class="doc-report doc-rail" style={{ '--doc-rail': authorTint(item().author, 50) }}>
          <Markdown text={report()} class="doc-prose--report" />
        </div>
      </Show>
      <Show when={steps() > 0 && ex().isExpanded(item().id)}>
        <Children item={item()} ctx={props.ctx} />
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
          <Line item={item()} ctx={props.ctx} slot={props.slot} lead={props.lead}>
            <Glyph kind="ok" />
            <span class="doc-verb">Answered</span>
            {/* The answer once: when a human message below carries it, the line names who answered. */}
            <Show
              when={!q()?.answerItemId}
              fallback={
                <Show when={q()?.answeredBy}>
                  {by => (
                    <span class="doc-answer" style={{ color: authorColor(by()) }} title={by().id}>
                      by {by().name}
                    </span>
                  )}
                </Show>
              }
            >
              <span
                class="doc-answer"
                style={{
                  color: q()?.answeredBy ? authorColor(q()!.answeredBy!) : 'var(--text-primary)',
                }}
                title={q()?.answeredBy?.name}
              >
                {q()?.answerText || q()?.answer || '(resumed)'}
              </span>
            </Show>
            <span class="doc-group-subject" title={prompt()}>
              {prompt()}
            </span>
          </Line>
          <Show when={ex().isExpanded(item().id)}>
            <div class="doc-rail doc-answered">
              <Markdown text={prompt()} class="doc-prose--small" />
              <Show when={(q()?.choices.length ?? 0) > 0}>
                <ul class="doc-choices-list">
                  <For each={q()?.choices ?? []}>
                    {choice => (
                      <li>
                        {choice.label}
                        <Show when={choice.description}> — {choice.description}</Show>
                      </li>
                    )}
                  </For>
                </ul>
              </Show>
              <Show when={q()?.answeredBy}>
                {by => <div class="doc-answered-by">Answered by {by().name}</div>}
              </Show>
            </div>
          </Show>
        </>
      }
    >
      <div class="doc-question">
        {props.slot}
        <div class="doc-question-head">
          {props.lead}
          {q()?.questionKind === 'confirmation' ? 'Approval needed' : 'Waiting for your answer'}
        </div>
        <Markdown text={prompt()} class="doc-prose--small doc-question-prompt" />
        <Show when={(q()?.choices.length ?? 0) > 0}>
          <div class="doc-choices">
            <For each={q()?.choices ?? []}>
              {choice => (
                <button type="button" class="doc-choice" title={choice.description}>
                  {choice.label}
                  <Show when={choice.recommended}>
                    <span class="doc-choice-note">recommended</span>
                  </Show>
                </button>
              )}
            </For>
          </div>
        </Show>
        <Show when={q()?.questionKind === 'free_form' || (q()?.choices.length ?? 0) === 0}>
          <div class="doc-choices">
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
      <Line item={item()} ctx={props.ctx} slot={props.slot} lead={props.lead} class="doc-hidden">
        <span class="doc-hairline" />
        <span class="doc-hidden-label">
          · {count()} hidden {count() === 1 ? 'event' : 'events'} ·
        </span>
        <span class="doc-hairline" />
      </Line>
      <Show when={ex().isExpanded(item().id)}>
        <Children item={item()} ctx={props.ctx} />
      </Show>
    </>
  );
}

// =============================================================================
// Rows
// =============================================================================

/** The first line's height per kind: the slot's box and where the margin's time sits. */
function firstLine(item: FeedItem): { height: number; top: number } {
  switch (item.kind) {
    case 'message':
    case 'completed':
      return { height: 22.5, top: 0 };
    case 'user':
      return { height: 22.5, top: 6 };
    case 'hidden':
      return { height: 16, top: 0 };
    case 'question':
      return item.question?.answered ? { height: 20, top: 0 } : { height: 20, top: 9 };
    default:
      return { height: 20, top: 0 };
  }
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

/** Levels 1–3 under an entry, on its rail: pipeline stages, details, raw (FST-C-9). */
function Ladder(props: { item: FeedItem; ctx: RowCtx }) {
  const level = () => props.ctx.expansion.level(props.item.id);
  // Level 1 adds a block here only for a pipeline (its stages); the rest of "open" is in the body.
  return (
    <Show when={level() >= 2 || (level() >= 1 && props.item.pipeline !== undefined)}>
      <FeedLadder
        item={props.item}
        expansion={props.ctx.expansion}
        onOpenInRawLlm={props.ctx.onOpenInRawLlm}
        class="doc-ladder doc-rail"
      />
    </Show>
  );
}

/** A top-level entry that starts a run: its author changed, or it is a question (FST-C-1). */
function startsRun(item: FeedItem): boolean {
  return (
    item.kind !== 'hidden' &&
    item.author.role !== 'system' &&
    (item.authorChange || item.kind === 'question')
  );
}

function Row(props: { item: FeedItem; ctx: RowCtx; nested?: boolean; gap?: number }) {
  const item = () => props.item;
  const labelled = () => !props.nested && startsRun(item());
  const mark = () =>
    !props.nested && item().kind !== 'hidden' && (item().showMark || isHuman(item().author));
  const newest = () => item().id === props.ctx.newestId;
  const line = () => firstLine(item());
  const vars = (): JSX.CSSProperties => ({
    '--doc-first-line': `${line().height}px`,
    '--doc-first-top': `${line().top}px`,
  });
  const hiddenMarker = () => item().kind === 'hidden' && item().marker === false;
  const slot = () => <Slot item={item()} ctx={props.ctx} mark={mark()} newest={newest()} />;
  const lead = () => (labelled() ? <AuthorLabel item={item()} spacer /> : undefined);
  return (
    <Show
      when={!hiddenMarker()}
      fallback={<div data-row-kind={item().kind} data-row-id={item().id} hidden />}
    >
      <Show
        when={!props.nested}
        fallback={
          <div
            {...feedRowProps(item(), props.ctx.expansion)}
            class="doc-nested"
            data-author={item().author.role}
            data-prose={isProse(item()) ? '' : undefined}
            style={vars()}
          >
            <Body item={item()} ctx={props.ctx} slot={slot()} lead={undefined} />
            <Ladder item={item()} ctx={props.ctx} />
          </div>
        }
      >
        <div
          {...feedRowProps(item(), props.ctx.expansion)}
          class="doc-entry"
          data-author={item().author.role}
          data-state={item().state}
          data-prose={isProse(item()) ? '' : undefined}
          data-labelled={labelled() ? '' : undefined}
          data-newest-entry={newest() ? '' : undefined}
          style={{
            ...vars(),
            ...(props.gap !== undefined ? { 'margin-top': `${props.gap}px` } : {}),
          }}
        >
          <div class="doc-row">
            <Body item={item()} ctx={props.ctx} slot={slot()} lead={lead()} />
            <Ladder item={item()} ctx={props.ctx} />
          </div>
        </div>
      </Show>
    </Show>
  );
}

interface Run {
  /** The entry that starts the run (its label is the run's), or none before the first. */
  head?: FeedItem;
  /** Indices into `items`. */
  indices: number[];
}

/** The entries in runs: a run starts at each labelled entry (FST-C-1). */
function runsOf(items: readonly FeedItem[]): Run[] {
  const runs: Run[] = [];
  items.forEach((item, index) => {
    if (startsRun(item) || runs.length === 0) {
      runs.push(startsRun(item) ? { head: item, indices: [index] } : { indices: [index] });
    } else {
      runs[runs.length - 1]!.indices.push(index);
    }
  });
  return runs;
}

/**
 * The run's label, sticky within the run (FEED-53, ≤ 24 px): at the run's
 * start it sits on its first entry's first line (in the margin, or on the
 * invisible spacer of the folded form); while the run scrolls past, it stays
 * at the top so the author is always named. It adds no height.
 */
function RunLabel(props: { head: FeedItem }) {
  const line = () => firstLine(props.head);
  const x = () => (props.head.kind === 'user' ? 14 : line().top > 0 ? 13 : 0);
  return (
    <div
      class="doc-run-label"
      style={{
        '--doc-label-y': `${line().top + (line().height - 20) / 2}px`,
        '--doc-label-x': `${x()}px`,
      }}
    >
      <AuthorLabel item={props.head} />
    </div>
  );
}

/** Style C (FST-C): the renderer. */
export function DocumentFeed(props: FeedRendererProps) {
  const newestId = createMemo(() => newestItemId(props.items));
  const ctx: RowCtx = {
    get expansion() {
      return props.expansion;
    },
    get verbosity() {
      return Number(props.verbosity);
    },
    get newestId() {
      return newestId();
    },
    get onOpenInRawLlm() {
      return props.onOpenInRawLlm;
    },
  };
  /** FST-29: 4 px between the entries of a turn, 12 px between turns; hidden / technical 2 px. */
  const gapOf = (index: number): number => {
    if (index === 0) return 0;
    const item = props.items[index]!;
    if (item.kind === 'hidden' || item.kind === 'technical') return 2;
    const prev = props.items[index - 1]!;
    if (item.authorChange && item.author.role !== 'system') return 12;
    if (prev.kind === 'user' || item.kind === 'question') return 12;
    // Footnotes under footnotes sit as a tight list (FST-C-3); prose and its first footnote 4 px.
    const prose = (kind: FeedItem['kind']) =>
      kind === 'message' || kind === 'completed' || kind === 'user';
    return prose(item.kind) || prose(prev.kind) ? 4 : 2;
  };
  const runs = createMemo(() => runsOf(props.items));
  return (
    <div class="doc-feed" data-testid="proto-document">
      <For each={runs()}>
        {run => (
          <section
            class="doc-run"
            style={{ 'margin-top': `${gapOf(run.indices[0]!)}px` }}
            data-author={run.head?.author.role}
          >
            <Show when={run.head}>{head => <RunLabel head={head()} />}</Show>
            <For each={run.indices}>
              {(index, i) => (
                <Row item={props.items[index]!} ctx={ctx} gap={i() === 0 ? 0 : gapOf(index)} />
              )}
            </For>
          </section>
        )}
      </For>
    </div>
  );
}
