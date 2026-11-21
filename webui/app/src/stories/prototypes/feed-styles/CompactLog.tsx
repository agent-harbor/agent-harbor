/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feed style `compact-log` — Compact log (style A, FST-A-1..8)
 * (specs/Design-System/WebUI/feed-styles.md §2): a dense single-column log,
 * one line per fact, a left author rail whose pattern carries the role
 * (agent solid, sub-agent dashed, self double, operator dotted, system none),
 * the model / person mark floating at the top-right of a run's first row.
 * The renderer contract is in styles.ts; the styling in CompactLog.css.
 */

import {
  For,
  Match,
  Show,
  Switch,
  createContext,
  createSignal,
  onCleanup,
  onMount,
  useContext,
  type JSX,
} from 'solid-js';

import './CompactLog.css';
import { AuthorMark, authorColor, authorTint } from './marks';
import type { FeedItem } from './model';
import type { FeedRendererProps } from './styles';
import { shownLines, type Expansion } from './useExpansion';

// =============================================================================
// Prose: a small markdown subset (paragraphs, lists, headings, code)
// =============================================================================

function inline(text: string): JSX.Element[] {
  const out: JSX.Element[] = [];
  const re = /`([^`]+)`|\*\*([^*]+)\*\*|\[([^\]]+)\]\([^)]+\)/g;
  let last = 0;
  for (let m = re.exec(text); m; m = re.exec(text)) {
    if (m.index > last) out.push(text.slice(last, m.index));
    if (m[1] !== undefined) out.push(<code>{m[1]}</code>);
    else if (m[2] !== undefined) out.push(<strong>{m[2]}</strong>);
    else out.push(m[3]!);
    last = m.index + m[0].length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

type Block =
  | { t: 'p'; text: string }
  | { t: 'h'; text: string }
  | { t: 'ul' | 'ol'; items: string[] }
  | { t: 'pre'; text: string };

function blocksOf(text: string): Block[] {
  const blocks: Block[] = [];
  const lines = text.split('\n');
  let para: string[] = [];
  const flush = () => {
    if (para.length) blocks.push({ t: 'p', text: para.join(' ') });
    para = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    if (/^\s*```/.test(line)) {
      flush();
      const code: string[] = [];
      for (i++; i < lines.length && !/^\s*```/.test(lines[i]!); i++) code.push(lines[i]!);
      blocks.push({ t: 'pre', text: code.join('\n') });
      continue;
    }
    const heading = /^#{1,6}\s+(.*)$/.exec(line);
    const bullet = /^\s*[-*+]\s+(.*)$/.exec(line);
    const ordered = /^\s*\d+[.)]\s+(.*)$/.exec(line);
    if (heading) {
      flush();
      blocks.push({ t: 'h', text: heading[1]! });
    } else if (bullet || ordered) {
      flush();
      const t = bullet ? 'ul' : 'ol';
      const prev = blocks[blocks.length - 1];
      const item = (bullet ?? ordered)![1]!;
      if (prev && prev.t === t) prev.items.push(item);
      else blocks.push({ t, items: [item] });
    } else if (!line.trim()) {
      flush();
    } else {
      para.push(line.trim());
    }
  }
  flush();
  return blocks;
}

/** Prose with an optional inline lead (a name, a label) and a trailing `… +N lines`. */
function Prose(props: { text: string; class?: string; lead?: JSX.Element; tail?: JSX.Element }) {
  const blocks = () => blocksOf(props.text);
  return (
    <div class={`cl-prose ${props.class ?? ''}`}>
      <For each={blocks()}>
        {(block, index) => {
          const lead = () => (index() === 0 ? props.lead : null);
          const tail = () => (index() === blocks().length - 1 ? props.tail : null);
          switch (block.t) {
            case 'p':
              return (
                <p>
                  {lead()}
                  {inline(block.text)}
                  {tail()}
                </p>
              );
            case 'h':
              return (
                <h4>
                  {lead()}
                  {inline(block.text)}
                  {tail()}
                </h4>
              );
            case 'pre':
              return (
                <>
                  {lead()}
                  <pre>{block.text}</pre>
                  {tail()}
                </>
              );
            default: {
              const List = block.t;
              return (
                <>
                  {lead()}
                  {List === 'ul' ? (
                    <ul>
                      <For each={block.items}>{item => <li>{inline(item)}</li>}</For>
                    </ul>
                  ) : (
                    <ol>
                      <For each={block.items}>{item => <li>{inline(item)}</li>}</For>
                    </ol>
                  )}
                  {tail()}
                </>
              );
            }
          }
        }}
      </For>
      <Show when={blocks().length === 0}>
        <p>
          {props.lead}
          {props.tail}
        </p>
      </Show>
    </div>
  );
}

// =============================================================================
// Pieces
// =============================================================================

type Rail = 'solid' | 'dashed' | 'double' | 'dotted' | 'none';

function railOf(item: FeedItem): Rail {
  switch (item.author.role) {
    case 'agent':
      return 'solid';
    case 'subagent':
      return 'dashed';
    case 'self':
      return 'double';
    case 'operator':
      return 'dotted';
    default:
      return 'none';
  }
}

function formatDuration(ms: number): string {
  if (ms < 1000) return '';
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`;
  const m = Math.floor(ms / 60_000);
  return `${m}m ${Math.round((ms % 60_000) / 1000)}s`;
}

type DotState = 'done' | 'failed' | 'running' | 'neutral';

function dotState(item: FeedItem): DotState {
  if (item.state === 'running') return 'running';
  if (item.state === 'failed' || item.failed > 0 || (item.exitCode ?? 0) !== 0) return 'failed';
  return 'done';
}

function Dot(props: { state: DotState }) {
  return <span class="cl-dot" data-state={props.state} aria-hidden="true" />;
}

/** A path, truncated in the middle: the directory shrinks, the file name stays. */
function Subject(props: { text: string; title?: string | undefined }) {
  const split = () => {
    const text = props.text;
    const cut = text.lastIndexOf('/', text.length - 2);
    if (cut <= 0 || /\s/.test(text)) return { dir: text, base: '' };
    return { dir: text.slice(0, cut + 1), base: text.slice(cut + 1) };
  };
  return (
    <span class="cl-subj" title={props.title ?? props.text}>
      <span class="cl-subj-dir">{split().dir}</span>
      <Show when={split().base}>
        <span class="cl-subj-base">{split().base}</span>
      </Show>
    </span>
  );
}

function copyText(item: FeedItem): string {
  if (item.command) return item.command;
  if (item.text) return item.text;
  return [item.title, item.detail].filter(Boolean).join(' — ');
}

/** The top-right corner: the mark (FST-6/9/10) and, on hover or focus, the row's actions. */
function Corner(props: { item: FeedItem; top?: string }) {
  const copy = () => {
    try {
      void navigator.clipboard?.writeText(copyText(props.item)).catch(() => {});
    } catch {
      /* clipboard unavailable */
    }
  };
  return (
    <div class="cl-corner" style={props.top ? { '--cl-l1-top': props.top } : undefined}>
      <span class="cl-markslot">
        <Show when={props.item.showMark}>
          <AuthorMark author={props.item.author} model={props.item.model} />
        </Show>
      </span>
      <span class="cl-actions">
        <button type="button" class="cl-icon-btn" aria-label="Copy" title="Copy" onClick={copy}>
          <svg
            width="14"
            height="14"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            aria-hidden="true"
          >
            <rect x="5.5" y="5.5" width="8" height="8" rx="1.5" />
            <path d="M10.5 3.5v-.5A1.5 1.5 0 0 0 9 1.5H4A1.5 1.5 0 0 0 2.5 3v5A1.5 1.5 0 0 0 4 9.5h.5" />
          </svg>
        </button>
      </span>
    </div>
  );
}

/** `… +N lines` / `less`: the clamp toggle (FST-12). */
function MoreToggle(props: {
  id: string;
  more: number;
  expansion: Expansion;
  full: boolean;
  /** Lines are cut by an ellipsis: offer the full view even with nothing clamped. */
  clipped?: boolean;
}) {
  return (
    <Show when={props.more > 0 || props.full || props.clipped}>
      <button
        type="button"
        class="cl-more"
        aria-expanded={props.full}
        onClick={e => {
          e.stopPropagation();
          props.expansion.toggleFull(props.id);
        }}
      >
        {props.full ? 'show less' : props.more > 0 ? `… +${props.more} lines` : 'wrap'}
      </button>
    </Show>
  );
}

/** An output line that only restates the exit status the header already shows (FEED-23). */
const EXIT_LINE = /^\s*(?:Error:\s*)?(?:Exit code|Process exited with code) -?\d+\s*$/;

/** Roughly the characters of 12 px mono a line holds before it ellipsizes at 1280. */
const LONG_LINE = 56;

/**
 * Output under the `⎿` connector (FST-A-4). Stderr lines carry a `!` gutter
 * mark and wrap; other lines end in an ellipsis (whole line in the tooltip)
 * until the row's text is shown in full, when they wrap too. Nothing runs
 * under the mark's gutter.
 */
function Output(props: {
  item: FeedItem;
  expansion: Expansion;
  sans?: boolean;
  lead?: JSX.Element;
}) {
  const shown = () => {
    const raw = shownLines(props.item, props.expansion);
    if (props.item.exitCode === undefined) return raw;
    const keep = raw.lines.map(line => !EXIT_LINE.test(line));
    return {
      lines: raw.lines.filter((_, i) => keep[i]),
      stderr: raw.stderr.filter((_, i) => keep[i]),
      more: raw.more,
    };
  };
  const full = () => props.expansion.isFull(props.item.id);
  const lines = () => shown().lines;
  const wrapAll = () => props.sans || full();
  /** A long line is clipped: offer the full view even when no line is clamped away. */
  const clipped = () =>
    !props.sans && lines().some((line, i) => !shown().stderr[i] && line.length > LONG_LINE);
  const toggle = () => (
    <MoreToggle
      id={props.item.id}
      more={shown().more}
      expansion={props.expansion}
      full={full() && (props.item.moreLines > 0 || clipped())}
      clipped={clipped()}
    />
  );
  return (
    <Show when={lines().length > 0 || props.lead}>
      <div class="cl-out">
        <span class="cl-out-conn" aria-hidden="true">
          ⎿
        </span>
        <div class="cl-out-lines" data-wrap={wrapAll() ? '' : undefined}>
          <Show when={props.lead}>
            <div class="cl-out-line">
              <span class={`cl-out-text ${props.sans ? 'cl-sans' : ''}`}>{props.lead}</span>
              <Show when={lines().length === 0}>{toggle()}</Show>
            </div>
          </Show>
          <For each={lines()}>
            {(line, i) => (
              <div class="cl-out-line" data-stderr={shown().stderr[i()] ? '' : undefined}>
                <Show when={!props.sans}>
                  <span class="cl-out-gut" aria-hidden="true">
                    {shown().stderr[i()] ? '!' : ''}
                  </span>
                </Show>
                <span
                  class={`cl-out-text ${props.sans ? 'cl-sans' : ''}`}
                  title={!wrapAll() && line.length > LONG_LINE ? line : undefined}
                >
                  {line || ' '}
                </span>
                <Show when={i() === lines().length - 1}>{toggle()}</Show>
              </div>
            )}
          </For>
        </div>
      </div>
    </Show>
  );
}

/** Children of a group / summary / hidden run: indented with a 1 px guide. */
function Children(props: { item: FeedItem; expansion: Expansion }) {
  return (
    <Show when={props.item.children.length > 0 && props.expansion.isExpanded(props.item.id)}>
      <div class="cl-children">
        <For each={props.item.children}>
          {child => <Row item={child} expansion={props.expansion} />}
        </For>
      </div>
    </Show>
  );
}

// =============================================================================
// Kinds
// =============================================================================

function stripVerb(detail: string, verb: string): string {
  return verb && detail.startsWith(`${verb} `) ? detail.slice(verb.length + 1) : detail;
}

function MessageRow(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const shown = () => shownLines(item(), props.expansion);
  const full = () => props.expansion.isFull(item().id) && item().moreLines > 0;
  const lead = () => {
    const i = item();
    if (i.kind === 'completed') return <span class="cl-name cl-muted">Completed</span>;
    if (i.author.role === 'subagent' && i.runStart)
      return (
        <span class="cl-name" style={{ color: authorColor(i.author) }}>
          {i.author.name}
        </span>
      );
    return null;
  };
  return (
    <>
      <Show when={item().kind === 'completed'}>
        <span class="cl-glyph" style={{ '--cl-l1': '25px' }} aria-hidden="true">
          <span class="cl-add">✓</span>
        </span>
      </Show>
      <div class="cl-text cl-wide">
        <Prose
          text={shown().lines.join('\n')}
          lead={lead()}
          tail={
            <MoreToggle
              id={item().id}
              more={shown().more}
              expansion={props.expansion}
              full={full()}
            />
          }
        />
      </div>
      <Corner item={item()} top="1px" />
    </>
  );
}

function UserRow(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const shown = () => shownLines(item(), props.expansion);
  const full = () => props.expansion.isFull(item().id) && item().moreLines > 0;
  return (
    <>
      <div class="cl-text cl-wide">
        <Prose
          text={shown().lines.join('\n')}
          lead={
            <span class="cl-name" style={{ color: authorColor(item().author) }}>
              {item().author.name}
            </span>
          }
          tail={
            <MoreToggle
              id={item().id}
              more={shown().more}
              expansion={props.expansion}
              full={full()}
            />
          }
        />
      </div>
      <Corner item={item()} top="1px" />
    </>
  );
}

function ThoughtRow(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const full = () => props.expansion.isFull(item().id);
  /** Detailed and Everything show thoughts in full (thoughtLines null). */
  const open = () => full() || item().moreLines === 0;
  const first = () => item().allLines.find(l => l.trim()) ?? '';
  const multi = () => item().allLines.filter(l => l.trim()).length > 1;
  return (
    <>
      <span class="cl-glyph" aria-hidden="true">
        ✻
      </span>
      <Show
        when={open() && multi()}
        fallback={
          <button
            type="button"
            class="cl-head cl-text cl-wide"
            aria-expanded={false}
            title={item().text}
            onClick={() => item().moreLines > 0 && props.expansion.toggleFull(item().id)}
          >
            <span class="cl-trunc cl-thought-stub">{first()}</span>
            <Show when={item().moreLines > 0}>
              <span class="cl-more" style={{ 'margin-left': 'auto' }}>
                +{item().moreLines} lines
              </span>
            </Show>
          </button>
        }
      >
        <div class="cl-text cl-wide">
          <Prose
            text={shownLines(item(), props.expansion).lines.join('\n')}
            class="cl-thought"
            tail={
              <MoreToggle
                id={item().id}
                more={0}
                expansion={props.expansion}
                full={full() && item().moreLines > 0}
              />
            }
          />
        </div>
      </Show>
      <Corner item={item()} />
    </>
  );
}

/** The shell tools: a call to one of them reads as a command whatever its category (one grammar). */
const SHELL_TOOLS =
  /^(?:bash|shell|sh|exec|exec_command|local_shell|run_shell_command|run_terminal_cmd)$/i;

const isShell = (item: FeedItem) =>
  item.command !== undefined || SHELL_TOOLS.test(item.tool ?? '') || item.kind === 'command';
const commandOf = (item: FeedItem) => item.command ?? item.subject;

/**
 * `$ cmd`, mono, clamped to 2 lines. When the clamp actually cuts it (measured),
 * a `more` toggle sits on the end of the second line, where the clamp cuts it.
 */
function CommandLine(props: { item: FeedItem; expansion: Expansion }) {
  const id = () => `${props.item.id}#cmd`;
  const full = () => props.expansion.isFull(id());
  const [cut, setCut] = createSignal(false);
  let box: HTMLDivElement | undefined;
  onMount(() => {
    if (!box) return;
    const check = () => {
      if (box && !full()) setCut(box.scrollHeight > box.clientHeight + 1);
    };
    check();
    const observer = new ResizeObserver(check);
    observer.observe(box);
    onCleanup(() => observer.disconnect());
  });
  return (
    <div class="cl-text cl-cmd-wrap">
      <div
        ref={box}
        class="cl-cmd"
        data-full={full() ? '' : undefined}
        title={commandOf(props.item)}
      >
        <span class="cl-prompt">$ </span>
        {commandOf(props.item)}
      </div>
      <Show when={cut() || full()}>
        <button
          type="button"
          class="cl-more cl-cmd-more"
          aria-expanded={full()}
          aria-label={full() ? 'Clamp the command' : 'Show the full command'}
          onClick={() => props.expansion.toggleFull(id())}
        >
          {full() ? 'less' : 'more'}
        </button>
      </Show>
    </div>
  );
}

/**
 * The right-side detail (FEED-23): whole parts in priority order (the
 * failure first). A part that does not fit wraps onto a clipped second line,
 * so the lowest-priority parts drop out whole — never cut mid-word.
 */
function Detail(props: { parts: (JSX.Element | false | '' | undefined)[]; title?: string }) {
  return (
    <span class="cl-detail" title={props.title}>
      <For each={props.parts.filter(Boolean)}>{part => <span class="cl-part">{part}</span>}</For>
    </span>
  );
}

function ToolRow(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const isCommand = () => isShell(item());
  const failed = () => dotState(item()) === 'failed';
  /** Lines (the output's, else the ones the detail counts: `Read 10 lines`), then bytes (dropped first). */
  const sizeParts = () => {
    const parts = item().sizeLabel.split(' · ').filter(Boolean).reverse();
    const counted = /\b\d+ lines?\b/.exec(item().detail)?.[0];
    return counted && !parts.some(part => /line/.test(part)) ? [counted, ...parts] : parts;
  };
  const detailParts = () => {
    const i = item();
    if (isCommand()) return sizeParts();
    const d = stripVerb(i.detail, i.verb);
    if (!d || /^error/i.test(d) || i.outputLines[0]?.startsWith(d.slice(0, 20))) {
      return sizeParts().filter(part => /line/.test(part));
    }
    return [d];
  };
  const failure = () => {
    const code = item().exitCode;
    if (code !== undefined && code !== 0) return `exit ${code}`;
    return failed() ? 'failed' : '';
  };
  return (
    <>
      <span class="cl-glyph">
        <Dot state={dotState(item())} />
      </span>
      <Show
        when={isCommand()}
        fallback={
          <div class="cl-head cl-text" title={item().rawTitle}>
            <span class="cl-verb">{item().verb}</span>
            <Show when={item().subject}>
              <Subject text={item().subject} title={item().fullPath} />
            </Show>
          </div>
        }
      >
        <CommandLine item={item()} expansion={props.expansion} />
      </Show>
      <Detail
        title={[item().detail, item().sizeLabel, formatDuration(item().durationMs)]
          .filter(Boolean)
          .join(' · ')}
        parts={[
          failure() && <span class="cl-fail">{failure()}</span>,
          detailParts()[0],
          formatDuration(item().durationMs),
          ...detailParts().slice(1),
        ]}
      />
      <Corner item={item()} />
      <Output item={item()} expansion={props.expansion} />
    </>
  );
}

const DIFF_CLAMP = 12;

/** The feed's verbosity, for rows at any depth (inline diffs from Detailed on). */
const VerbosityContext = createContext(1);

function EditRow(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const verbosity = useContext(VerbosityContext);
  const diffId = () => `${item().id}#diff`;
  const diffLines = () => item().diff?.lines ?? [];
  const showDiff = () => verbosity >= 2 && diffLines().length > 0;
  const fullDiff = () => props.expansion.isFull(diffId());
  const visible = () => (fullDiff() ? diffLines() : diffLines().slice(0, DIFF_CLAMP));
  const hiddenDiff = () => diffLines().length - visible().length;
  const verb = () => {
    return item().verb;
  };
  const counts = () => item().diff;
  return (
    <>
      <span class="cl-glyph" aria-hidden="true">
        {item().state === 'failed' ? <Dot state="failed" /> : '✎'}
      </span>
      <div class="cl-head cl-text" title={item().rawTitle}>
        <span class="cl-verb">{verb()}</span>
        <Subject text={item().diff?.path ?? item().subject} title={item().fullPath} />
      </div>
      <Detail
        title={[item().detail, counts() ? `+${counts()!.added} −${counts()!.removed}` : '']
          .filter(Boolean)
          .join(' · ')}
        parts={[
          item().state === 'failed' && <span class="cl-fail">failed</span>,
          counts() ? (
            <span class="cl-counts">
              <span class="cl-add">+{counts()!.added}</span>
              <Show when={counts()!.change !== 'added' && (counts()!.change || counts()!.removed)}>
                {' '}
                <span class="cl-del">−{counts()!.removed}</span>
              </Show>
            </span>
          ) : (
            stripVerb(item().detail, item().verb)
          ),
        ]}
      />
      <Corner item={item()} />
      <Show when={showDiff()}>
        <div class="cl-block">
          <div class="cl-diff" aria-label={`Diff of ${item().diff?.path ?? ''}`}>
            <For each={visible()}>
              {(line, i) => (
                <div class="cl-diff-line" data-t={line.type}>
                  <span class="cl-diff-sign" aria-hidden="true">
                    {line.type === '-' ? '−' : line.type}
                  </span>
                  <span class="cl-diff-text">{line.text || ' '}</span>
                  <Show when={i() === visible().length - 1}>
                    <MoreToggle
                      id={diffId()}
                      more={hiddenDiff()}
                      expansion={props.expansion}
                      full={fullDiff() && diffLines().length > DIFF_CLAMP}
                    />
                  </Show>
                </div>
              )}
            </For>
          </div>
        </div>
      </Show>
      <Show when={!showDiff()}>
        <Show when={item().outputLines.length > 0 && item().state === 'failed'}>
          <Output item={item()} expansion={props.expansion} />
        </Show>
      </Show>
    </>
  );
}

function GroupRow(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const open = () => props.expansion.isExpanded(item().id);
  return (
    <>
      <span class="cl-glyph">
        <Dot state={dotState(item())} />
      </span>
      <button
        type="button"
        class="cl-head cl-text"
        aria-expanded={open()}
        onClick={() => props.expansion.toggle(item().id)}
      >
        <span class="cl-chev" aria-hidden="true">
          {open() ? '▾' : '▸'}
        </span>
        <span class="cl-verb">{item().verb}</span>
        <Show when={item().subject}>
          <span class="cl-trunc cl-muted" title={item().subject}>
            {item().subject}
          </span>
        </Show>
      </button>
      <Detail
        parts={[
          item().failed > 0 && <span class="cl-fail">{item().failed} failed</span>,
          formatDuration(item().durationMs),
        ]}
      />
      <Corner item={item()} />
      <Children item={item()} expansion={props.expansion} />
    </>
  );
}

function SubagentRow(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const name = () => item().author.name;
  const task = () => item().subagentName || item().subject;
  const open = () => props.expansion.isExpanded(item().id);
  const status = () => {
    const i = item();
    const d = i.detail;
    if (i.state === 'failed') return <span class="cl-fail">{d || 'Failed'}</span>;
    return d;
  };
  return (
    <>
      <span class="cl-glyph">
        <Dot state={dotState(item())} />
      </span>
      <div class="cl-head cl-text" title={item().rawTitle}>
        <Show when={item().children.length > 0}>
          <button
            type="button"
            class="cl-chev-btn"
            aria-expanded={open()}
            aria-label={open() ? 'Collapse sub-agent steps' : 'Expand sub-agent steps'}
            onClick={() => props.expansion.toggle(item().id)}
          >
            {open() ? '▾' : '▸'}
          </button>
        </Show>
        <span class="cl-verb" style={{ color: authorColor(item().author) }}>
          {name()}
        </span>
        <Show when={task() && task() !== name()}>
          <span class="cl-trunc">{task()}</span>
        </Show>
      </div>
      <span class="cl-detail" />
      <Corner item={item()} />
      <Output item={item()} expansion={props.expansion} sans lead={status()} />
      <Children item={item()} expansion={props.expansion} />
    </>
  );
}

function QuestionRow(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const q = () => item().question;
  const open = () => props.expansion.isExpanded(item().id);
  const prompt = () => q()?.prompt || item().text || item().title;
  const by = () => q()?.answeredBy;
  return (
    <Show
      when={q()?.answered && !open()}
      fallback={
        <>
          <span class="cl-glyph" aria-hidden="true">
            <span class="cl-qglyph">?</span>
          </span>
          <div class="cl-text cl-wide">
            <Prose text={prompt()} lead={<span class="cl-qlabel">Question</span>} />
            <div class="cl-choices">
              <For each={q()?.choices ?? []}>
                {choice => (
                  <button
                    type="button"
                    class="cl-choice"
                    title={choice.description}
                    data-recommended={choice.recommended ? '' : undefined}
                    disabled={q()?.answered}
                  >
                    {choice.label}
                    {choice.recommended ? ' (recommended)' : ''}
                  </button>
                )}
              </For>
              <Show when={!q()?.answered && (q()?.choices.length ?? 0) === 0}>
                <input class="cl-input" placeholder="Type an answer…" aria-label="Answer" />
              </Show>
              <Show when={q()?.answered}>
                <button
                  type="button"
                  class="cl-more"
                  onClick={() => props.expansion.toggle(item().id)}
                >
                  collapse
                </button>
              </Show>
            </div>
          </div>
          <Corner item={item()} top="1px" />
        </>
      }
    >
      <span class="cl-glyph" aria-hidden="true">
        <span style={{ color: by() ? authorColor(by()!) : 'var(--proto-diff-add-fg)' }}>✓</span>
      </span>
      <button
        type="button"
        class="cl-head cl-text cl-wide"
        aria-expanded={false}
        title={prompt()}
        onClick={() => props.expansion.toggle(item().id)}
      >
        <span class="cl-verb" style={{ color: by() ? authorColor(by()!) : 'var(--text-primary)' }}>
          Answered{by() ? ` by ${by()!.name}` : ''}:
        </span>
        <span class="cl-answer-rest">
          <span class="cl-trunc cl-answer" style={{ color: by() ? authorColor(by()!) : undefined }}>
            {q()?.answer || ''}
          </span>
          <span class="cl-trunc cl-muted cl-answer-q">· {prompt()}</span>
        </span>
      </button>
      <Corner item={item()} />
    </Show>
  );
}

function HiddenRow(props: { item: FeedItem; expansion: Expansion }) {
  const open = () => props.expansion.isExpanded(props.item.id);
  const count = () => props.item.hiddenCount ?? props.item.children.length;
  return (
    <>
      <button
        type="button"
        class="cl-hidden"
        aria-expanded={open()}
        aria-label={`${open() ? 'Hide' : 'Show'} ${count()} hidden events`}
        onClick={() => props.expansion.toggle(props.item.id)}
      >
        {open() ? `▾ ${count()} hidden` : `· ${count()} hidden ·`}
      </button>
      <Children item={props.item} expansion={props.expansion} />
    </>
  );
}

function TechnicalRow(props: { item: FeedItem }) {
  const item = () => props.item;
  return (
    <>
      <span class="cl-glyph" aria-hidden="true">
        ·
      </span>
      <div
        class="cl-tech cl-text cl-wide cl-trunc"
        title={[item().rawTitle, item().text].join('\n')}
      >
        {item().title}
        <Show when={item().detail}>
          <span> · {item().detail}</span>
        </Show>
      </div>
    </>
  );
}

function OtherRow(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const system = () => item().author.role === 'system';
  return (
    <>
      <span class="cl-glyph" aria-hidden="true">
        {system() ? '·' : <Dot state={item().state === 'failed' ? 'failed' : 'neutral'} />}
      </span>
      <div class="cl-head cl-text" title={item().rawTitle}>
        <span class={system() ? 'cl-muted' : 'cl-verb'}>{item().verb || item().title}</span>
        <Show when={item().subject}>
          <span class="cl-trunc cl-muted">{item().subject}</span>
        </Show>
      </div>
      <Detail parts={[item().detail]} title={item().detail} />
      <Corner item={item()} />
      <Output item={item()} expansion={props.expansion} />
      <Children item={item()} expansion={props.expansion} />
    </>
  );
}

// =============================================================================
// Row
// =============================================================================

function Row(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const pending = () => item().kind === 'question' && !item().question?.answered;
  const rail = (): Rail => (pending() ? 'solid' : railOf(item()));
  const style = (): JSX.CSSProperties => ({
    '--cl-rail': pending() ? 'var(--status-warning)' : authorColor(item().author),
    '--cl-tint': authorTint(item().author, 6),
  });
  return (
    <Show when={item().kind !== 'hidden' || item().marker || item().depth > 0}>
      <div
        class={`cl-row ${item().runStart ? 'cl-run' : ''}`}
        data-row-kind={item().kind}
        data-row-id={item().id}
        data-author={item().author.role}
        data-depth={item().depth}
        data-rail={rail()}
        data-question={
          item().kind === 'question' ? (pending() ? 'pending' : 'answered') : undefined
        }
        style={style()}
      >
        <Switch fallback={<OtherRow item={item()} expansion={props.expansion} />}>
          <Match when={item().kind === 'message' || item().kind === 'completed'}>
            <MessageRow item={item()} expansion={props.expansion} />
          </Match>
          <Match when={item().kind === 'user'}>
            <UserRow item={item()} expansion={props.expansion} />
          </Match>
          <Match when={item().kind === 'thought'}>
            <ThoughtRow item={item()} expansion={props.expansion} />
          </Match>
          <Match when={item().kind === 'tool' || item().kind === 'command'}>
            <ToolRow item={item()} expansion={props.expansion} />
          </Match>
          <Match when={item().kind === 'edit'}>
            <EditRow item={item()} expansion={props.expansion} />
          </Match>
          <Match when={item().kind === 'group' || item().kind === 'summary'}>
            <GroupRow item={item()} expansion={props.expansion} />
          </Match>
          <Match when={item().kind === 'subagent'}>
            <SubagentRow item={item()} expansion={props.expansion} />
          </Match>
          <Match when={item().kind === 'question'}>
            <QuestionRow item={item()} expansion={props.expansion} />
          </Match>
          <Match when={item().kind === 'hidden'}>
            <HiddenRow item={item()} expansion={props.expansion} />
          </Match>
          <Match when={item().kind === 'technical'}>
            <TechnicalRow item={item()} />
          </Match>
        </Switch>
      </div>
    </Show>
  );
}

export function CompactLogFeed(props: FeedRendererProps) {
  // Read once: the story passes `expansion={createExpansion()}` through `Dynamic`, whose
  // prop getter would build a fresh (empty) state on every read.
  const expansion = props.expansion;
  return (
    <VerbosityContext.Provider value={props.verbosity}>
      <div class="cl-feed" data-testid="proto-compact-log">
        <For each={props.items}>{item => <Row item={item} expansion={expansion} />}</For>
      </div>
    </VerbosityContext.Provider>
  );
}
