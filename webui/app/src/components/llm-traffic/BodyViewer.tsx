/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Request and Response tabs' body viewer (specs/LLM-Traffic-Visualizer.md
 * LTV-AREQ4, LTV-AREQ5): the headers collapsed above the body with redacted
 * values marked, a Tree | Pretty | Raw toggle, find-in-body with a match
 * count, and for a streamed response an Assembled | Events toggle. Nothing
 * huge renders eagerly: the JSON tree builds its children on expand (strings
 * over 2 KB clamped, arrays paged by 100), text past 200 KB goes to a
 * virtualized line viewer, and past 5 MB the viewer offers the download.
 */

import { createMemo, createSignal, For, onCleanup, Show, type JSX } from 'solid-js';

import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import type { LlmTrafficPart, LlmTrafficParsedResponse } from '@agent-harbor/rest-client';

import { collapseSseEvents, isSse, sseEvents } from '~/viewmodel/llm-traffic-turn';
import { formatBytes } from '~/viewmodel/llm-traffic-table';

/** Text past this many bytes is shown in the virtualized line viewer. */
export const LINE_VIEWER_FROM = 200 * 1024;
/** Past this many bytes the viewer offers the download instead. */
export const DOWNLOAD_FROM = 5 * 1024 * 1024;
/** Strings longer than this are clamped in the tree. */
export const TREE_STRING_CLAMP = 2048;
/** Arrays page by this many items. */
export const TREE_PAGE = 100;

const SEGMENTED = 'rounded px-1.5 py-0.5 text-[11px]';
const segmentClass = (on: boolean) =>
  `${SEGMENTED} ${on ? 'bg-brand/15 text-brand' : 'text-secondary hover:bg-surface-hover hover:text-primary'}`;

export function Segmented<T extends string>(props: {
  value: T;
  options: readonly (readonly [T, Msg])[];
  onChange: (value: T) => void;
  label: Msg;
}): JSX.Element {
  return (
    <span
      class="inline-flex items-center gap-0.5 rounded-md bg-surface-hover/40 p-0.5"
      role="radiogroup"
      aria-label={format(props.label)}
    >
      <For each={props.options}>
        {([value, label]) => (
          <button
            type="button"
            role="radio"
            aria-checked={props.value === value}
            class={segmentClass(props.value === value)}
            onClick={() => props.onChange(value)}
          >
            {format(label)}
          </button>
        )}
      </For>
    </span>
  );
}

// ---------------------------------------------------------------------------
// Words
// ---------------------------------------------------------------------------

function showSizeText(size: string): string {
  return format(t({ comment: 'size of a clamped string, such as 4.1 KB' })`show ${size}`);
}

function toggleNodeLabel(open: boolean, path: string): string {
  // The JSON path (`$.messages[0]`) is data.
  return open
    ? format(t({ comment: 'path is a JSON path such as $.messages[0]' })`Collapse ${path}`)
    : format(t({ comment: 'path is a JSON path such as $.messages[0]' })`Expand ${path}`);
}

function showMoreText(count: number, remaining: number): string {
  return format(
    t({
      comment: 'count items of the remaining ones of a JSON array',
    })`show ${count} more of ${remaining}`,
  );
}

function eventCountText(count: number): string {
  return format(tn('{$count} event', '{$count} events', { count }));
}

function notCapturedText(what: 'request' | 'response'): string {
  return what === 'request'
    ? format(t`No request was captured.`)
    : format(t`No response was captured.`);
}

function headersText(count: number): string {
  return format(t({ comment: 'count is the number of HTTP headers' })`Headers (${count})`);
}

function missingChunksText(chunks: string): string {
  return format(
    t({
      comment: 'chunks is a list of chunk numbers',
    })`Missing chunks: ${chunks}; the body below has gaps.`,
  );
}

function tooLargeText(size: string): string {
  return format(t({ comment: 'size such as 6.2 MB' })`The body is ${size}: too large to show.`);
}

function findLabel(what: 'request' | 'response'): string {
  return what === 'request'
    ? format(t`Find in the request body`)
    : format(t`Find in the response body`);
}

function matchCountText(count: number): string {
  return format(tn('{$count} match', '{$count} matches', { count }));
}

// ---------------------------------------------------------------------------
// JSON tree
// ---------------------------------------------------------------------------

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

function preview(value: Json): string {
  if (Array.isArray(value)) return `[${value.length}]`;
  if (value && typeof value === 'object') {
    const keys = Object.keys(value);
    return `{${keys.slice(0, 3).join(', ')}${keys.length > 3 ? ', …' : ''}}`;
  }
  return JSON.stringify(value);
}

function JsonString(props: { value: string; find: string }): JSX.Element {
  const [all, setAll] = createSignal(false);
  const long = () => props.value.length > TREE_STRING_CLAMP;
  return (
    <span class="whitespace-pre-wrap break-words text-status-success">
      "
      <Highlight
        text={long() && !all() ? props.value.slice(0, TREE_STRING_CLAMP) : props.value}
        find={props.find}
      />
      "
      <Show when={long() && !all()}>
        <button
          type="button"
          class="ms-1 text-[11px] text-brand hover:underline"
          onClick={() => setAll(true)}
        >
          {showSizeText(formatBytes(props.value.length))}
        </button>
      </Show>
    </span>
  );
}

function JsonNode(props: {
  name: string;
  value: Json;
  path: string;
  depth: number;
  openTo: number;
  find: string;
}): JSX.Element {
  const container = () => props.value !== null && typeof props.value === 'object';
  const [open, setOpen] = createSignal(props.depth < props.openTo);
  const [shown, setShown] = createSignal(TREE_PAGE);
  const entries = createMemo((): [string, Json][] => {
    const value = props.value;
    if (Array.isArray(value))
      return value.slice(0, shown()).map((item, index) => [String(index), item]);
    if (value && typeof value === 'object') return Object.entries(value);
    return [];
  });
  const total = () => (Array.isArray(props.value) ? props.value.length : 0);
  const childPath = (key: string) =>
    Array.isArray(props.value) ? `${props.path}[${key}]` : `${props.path}.${key}`;
  return (
    <div
      class="font-mono text-[11px] leading-4"
      style={{ 'padding-left': props.depth > 0 ? '12px' : '0' }}
    >
      <span class="group inline" title={props.path}>
        <Show when={container()} fallback={<span class="inline-block w-3" />}>
          <button
            type="button"
            class="inline-block w-3 text-muted"
            aria-expanded={open()}
            aria-label={toggleNodeLabel(open(), props.path)}
            onClick={() => setOpen(value => !value)}
          >
            {open() ? '▾' : '▸'}
          </button>
        </Show>
        <Show when={props.name !== ''}>
          <span class="text-brand">{props.name}</span>
          <span class="text-muted">: </span>
        </Show>
      </span>
      <Show
        when={container()}
        fallback={
          typeof props.value === 'string' ? (
            <JsonString value={props.value} find={props.find} />
          ) : (
            <span class="text-status-warning-text">{JSON.stringify(props.value)}</span>
          )
        }
      >
        <Show when={open()} fallback={<span class="text-muted">{preview(props.value)}</span>}>
          <span class="text-muted">{Array.isArray(props.value) ? `[${total()}]` : ''}</span>
          <For each={entries()}>
            {([key, child]) => (
              <JsonNode
                name={key}
                value={child}
                path={childPath(key)}
                depth={props.depth + 1}
                openTo={props.openTo}
                find={props.find}
              />
            )}
          </For>
          <Show when={total() > shown()}>
            <button
              type="button"
              class="ps-4 text-[11px] text-brand hover:underline"
              onClick={() => setShown(n => n + TREE_PAGE)}
            >
              {showMoreText(Math.min(TREE_PAGE, total() - shown()), total() - shown())}
            </button>
          </Show>
        </Show>
      </Show>
    </div>
  );
}

/**
 * A collapsible JSON tree; children are built when their parent opens. An
 * object's fields are the top level (no root line).
 */
export function JsonTree(props: {
  value: unknown;
  openTo?: number;
  find?: string;
  /** A tool call's arguments: no expand controls. */
  bare?: boolean;
}): JSX.Element {
  const [level, setLevel] = createSignal(props.openTo ?? 2);
  const [generation, setGeneration] = createSignal(0);
  const expand = (to: number) => {
    setLevel(to);
    setGeneration(g => g + 1);
  };
  const fields = (): [string, Json][] => {
    const value = props.value as Json;
    return value && typeof value === 'object' && !Array.isArray(value)
      ? Object.entries(value)
      : [['', value]];
  };
  return (
    <div data-testid="json-tree" dir="ltr">
      <Show when={!props.bare}>
        <div class="mb-1 flex items-center gap-1 text-[11px] text-muted">
          {format(t({ ctx: 'json tree depth' })`expand`)}
          <For each={[1, 2, 99] as const}>
            {to => (
              <button
                type="button"
                class="rounded px-1 hover:bg-surface-hover hover:text-primary"
                onClick={() => expand(to)}
              >
                {to === 99 ? format(t({ ctx: 'json tree depth' })`all`) : to}
              </button>
            )}
          </For>
        </div>
      </Show>
      <For each={[generation()]}>
        {() => (
          <For each={fields()}>
            {([key, child]) => (
              <JsonNode
                name={key}
                value={child}
                path={key ? `$.${key}` : '$'}
                depth={0}
                openTo={Math.max(0, level() - 1)}
                find={props.find ?? ''}
              />
            )}
          </For>
        )}
      </For>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Text: highlight, line viewer
// ---------------------------------------------------------------------------

/** `text` with every case-insensitive match of `find` marked. */
export function Highlight(props: { text: string; find: string }): JSX.Element {
  const parts = createMemo(() => {
    const needle = props.find.toLowerCase();
    if (!needle) return [{ text: props.text, hit: false }];
    const out: { text: string; hit: boolean }[] = [];
    const hay = props.text.toLowerCase();
    let at = 0;
    for (let i = hay.indexOf(needle); i >= 0; i = hay.indexOf(needle, i + needle.length)) {
      if (i > at) out.push({ text: props.text.slice(at, i), hit: false });
      out.push({ text: props.text.slice(i, i + needle.length), hit: true });
      at = i + needle.length;
    }
    if (at < props.text.length) out.push({ text: props.text.slice(at), hit: false });
    return out;
  });
  return (
    <For each={parts()}>
      {part =>
        part.hit ? (
          <mark class="rounded-sm bg-status-warning/40 text-primary">{part.text}</mark>
        ) : (
          part.text
        )
      }
    </For>
  );
}

const LINE_HEIGHT = 16;

/** A long text, only the lines near the viewport rendered (LTV-AREQ5). */
export function LineViewer(props: { text: string; find: string; wrap?: boolean }): JSX.Element {
  const lines = createMemo(() => props.text.split('\n'));
  const [top, setTop] = createSignal(0);
  const [height, setHeight] = createSignal(600);
  let scroller: HTMLDivElement | undefined;
  const start = () => Math.max(0, Math.floor(top() / LINE_HEIGHT) - 50);
  const end = () => Math.min(lines().length, Math.ceil((top() + height()) / LINE_HEIGHT) + 50);
  const observer =
    typeof ResizeObserver !== 'undefined'
      ? new ResizeObserver(entries => setHeight(entries[0]?.contentRect.height || 600))
      : undefined;
  onCleanup(() => observer?.disconnect());
  return (
    <div
      ref={el => {
        scroller = el;
        observer?.observe(el);
      }}
      class="max-h-[60vh] min-h-[8rem] overflow-auto font-mono text-[11px]"
      dir="ltr"
      data-testid="line-viewer"
      onScroll={() => setTop(scroller?.scrollTop ?? 0)}
    >
      <div style={{ height: `${lines().length * LINE_HEIGHT}px`, position: 'relative' }}>
        <div style={{ transform: `translateY(${start() * LINE_HEIGHT}px)` }}>
          <For each={lines().slice(start(), end())}>
            {(line, index) => (
              <div class="flex whitespace-pre" style={{ height: `${LINE_HEIGHT}px` }}>
                <span class="w-12 flex-none select-none pe-2 text-end text-muted">
                  {start() + index() + 1}
                </span>
                <span>
                  <Highlight text={line} find={props.find} />
                </span>
              </div>
            )}
          </For>
        </div>
      </div>
    </div>
  );
}

function TextBody(props: { text: string; find: string; wrap: boolean }): JSX.Element {
  return (
    <Show
      when={props.text.length <= LINE_VIEWER_FROM}
      fallback={<LineViewer text={props.text} find={props.find} />}
    >
      <pre
        dir="ltr"
        class={`font-mono text-[11px] leading-4 ${props.wrap ? 'whitespace-pre-wrap break-words' : 'overflow-x-auto whitespace-pre'}`}
      >
        <Highlight text={props.text} find={props.find} />
      </pre>
    </Show>
  );
}

// ---------------------------------------------------------------------------
// SSE events
// ---------------------------------------------------------------------------

export function SseEventsTable(props: { body: string; find: string }): JSX.Element {
  const [showPing, setShowPing] = createSignal(false);
  const [collapse, setCollapse] = createSignal(true);
  const [open, setOpen] = createSignal<number | undefined>();
  const all = createMemo(() => sseEvents(props.body));
  const rows = createMemo(() =>
    collapse()
      ? collapseSseEvents(all(), showPing())
      : all().filter(e => showPing() || e.type !== 'ping'),
  );
  return (
    <div data-testid="sse-events">
      <div class="mb-1 flex items-center gap-3 text-[11px] text-muted">
        <span>{eventCountText(all().length)}</span>
        <label class="flex cursor-pointer items-center gap-1">
          <button
            type="button"
            role="switch"
            aria-checked={collapse()}
            class={segmentClass(collapse())}
            onClick={() => setCollapse(v => !v)}
          >
            {format(t`collapse deltas`)}
          </button>
        </label>
        <button
          type="button"
          role="switch"
          aria-checked={showPing()}
          class={segmentClass(showPing())}
          onClick={() => setShowPing(v => !v)}
        >
          {/* The SSE event type it shows or hides, as the provider names it. */}
          {format(verbatim('ping'))}
        </button>
      </div>
      <div role="table" class="font-mono text-[11px]" dir="ltr">
        <div
          role="row"
          class="flex gap-2 border-b border-bdr-subtle py-0.5 text-[11px] uppercase text-muted"
        >
          <span class="w-8 text-end">#</span>
          <span class="w-40">{format(t({ ctx: 'sse events column' })`type`)}</span>
          <span class="w-8 text-end">{format(t({ ctx: 'sse events column' })`idx`)}</span>
          <span class="flex-1">{format(t({ ctx: 'sse events column' })`data`)}</span>
        </div>
        <For each={rows()}>
          {event => (
            <>
              <div
                role="row"
                class="flex cursor-pointer gap-2 py-0.5 hover:bg-surface-hover"
                onClick={() => setOpen(open() === event.n ? undefined : event.n)}
              >
                <span class="w-8 text-end text-muted">{event.n}</span>
                <span class="w-40 truncate text-brand">
                  {event.type}
                  {event.count > 1 ? ` ×${event.count}` : ''}
                </span>
                <span class="w-8 text-end text-muted">{event.index ?? ''}</span>
                <span class="min-w-0 flex-1 truncate">
                  <Highlight
                    text={event.count > 1 && event.text !== undefined ? event.text : event.data}
                    find={props.find}
                  />
                </span>
              </div>
              <Show when={open() === event.n}>
                <pre class="ms-10 whitespace-pre-wrap break-words border-s border-bdr-subtle ps-2 text-[11px]">
                  {event.count > 1 && event.text !== undefined
                    ? event.text
                    : prettyJson(event.data)}
                </pre>
              </Show>
            </>
          )}
        </For>
      </div>
    </div>
  );
}

function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

function countMatches(text: string, find: string): number {
  if (!find) return 0;
  const hay = text.toLowerCase();
  const needle = find.toLowerCase();
  let n = 0;
  for (let i = hay.indexOf(needle); i >= 0; i = hay.indexOf(needle, i + needle.length)) n++;
  return n;
}

// ---------------------------------------------------------------------------
// The viewer
// ---------------------------------------------------------------------------

type Mode = 'tree' | 'pretty' | 'raw';

export interface BodyViewerProps {
  part: LlmTrafficPart | undefined;
  what: 'request' | 'response';
  /** The response, rebuilt (the Assembled view of a stream). */
  assembled?: LlmTrafficParsedResponse | undefined;
  /** Why there is no body, when the capture held none. */
  absentReason?: string;
}

export function BodyViewer(props: BodyViewerProps): JSX.Element {
  const [mode, setMode] = createSignal<Mode>('tree');
  const [stream, setStream] = createSignal<'assembled' | 'events'>('assembled');
  const [headersOpen, setHeadersOpen] = createSignal(false);
  const [find, setFind] = createSignal('');
  const [wrap, setWrap] = createSignal(true);
  const body = () => props.part?.body ?? '';
  const sse = createMemo(() => props.what === 'response' && isSse(body()));
  const parsed = createMemo((): { ok: true; value: unknown } | { ok: false } => {
    if (sse() || body().length > DOWNLOAD_FROM) return { ok: false };
    try {
      return { ok: true, value: JSON.parse(body()) };
    } catch {
      return { ok: false };
    }
  });
  const pretty = createMemo(() =>
    parsed().ok ? JSON.stringify((parsed() as { value: unknown }).value, null, 2) : body(),
  );
  const shownText = () =>
    sse() && stream() === 'assembled'
      ? JSON.stringify(props.assembled ?? {}, null, 2)
      : mode() === 'raw'
        ? body()
        : pretty();
  const matches = createMemo(() =>
    countMatches(sse() && stream() === 'events' ? body() : shownText(), find()),
  );
  const download = createMemo(() => {
    if (body().length <= DOWNLOAD_FROM || typeof URL === 'undefined' || !URL.createObjectURL)
      return undefined;
    return URL.createObjectURL(new Blob([body()], { type: 'text/plain' }));
  });
  onCleanup(() => {
    const url = download();
    if (url) URL.revokeObjectURL(url);
  });
  return (
    <Show
      when={props.part}
      fallback={
        <p class="p-3 text-xs text-muted">{props.absentReason ?? notCapturedText(props.what)}</p>
      }
    >
      {part => (
        <div class="flex flex-col gap-2 p-2 text-xs" data-testid={`${props.what}-viewer`}>
          <section class="rounded border border-bdr-subtle">
            <button
              type="button"
              class="flex w-full items-center gap-1 px-2 py-1 text-start text-[11px] text-secondary hover:text-primary"
              aria-expanded={headersOpen()}
              onClick={() => setHeadersOpen(v => !v)}
            >
              {headersOpen() ? '▾' : '▸'} {headersText(part().headers.length)}
              <Show when={part().headers.some(([, value]) => value.includes('REDACTED'))}>
                <span class="text-[11px] text-muted">{format(t`· some redacted`)}</span>
              </Show>
            </button>
            <Show when={headersOpen()}>
              <table class="mx-2 mb-1 font-mono text-[11px]" dir="ltr">
                <tbody>
                  <For each={part().headers}>
                    {([name, value]) => (
                      <tr>
                        <td class="pe-3 align-top text-muted">{name}</td>
                        <td
                          class="break-all"
                          classList={{ 'italic text-muted': value.includes('REDACTED') }}
                        >
                          {value}
                        </td>
                      </tr>
                    )}
                  </For>
                </tbody>
              </table>
            </Show>
          </section>
          <Show when={(part().missingChunks ?? []).length > 0}>
            <p class="text-status-warning-text" role="note">
              {missingChunksText((part().missingChunks ?? []).join(', '))}
            </p>
          </Show>
          <Show when={part().incomplete}>
            <p class="text-status-warning-text" role="note">
              {format(t`Incomplete: the exchange broke off.`)}
            </p>
          </Show>
          <Show when={part().bodyOmitted}>
            <p class="text-muted">
              {format(t`The body was not recorded (metadata-only capture).`)}
            </p>
          </Show>
          <Show
            when={!download()}
            fallback={
              <p class="text-secondary" data-testid="body-download">
                {tooLargeText(formatBytes(body().length))}{' '}
                <a class="text-brand" href={download()} download={`${props.what}.txt`}>
                  {format(t({ ctx: 'verb' })`Download`)}
                </a>{' '}
                ·{' '}
                <a class="text-brand" href={download()} target="_blank" rel="noopener">
                  {format(t`Open raw`)}
                </a>
              </p>
            }
          >
            <div class="flex flex-wrap items-center gap-2">
              <Show
                when={sse()}
                fallback={
                  <Segmented
                    label={t`Body format`}
                    value={mode()}
                    onChange={setMode}
                    options={[
                      ['tree', t({ ctx: 'body format' })`Tree`],
                      ['pretty', t({ ctx: 'body format' })`Pretty`],
                      ['raw', t({ ctx: 'body format' })`Raw`],
                    ]}
                  />
                }
              >
                <Segmented
                  label={t({ ctx: 'response stream view' })`Stream`}
                  value={stream()}
                  onChange={setStream}
                  options={[
                    ['assembled', t({ ctx: 'response stream view' })`Assembled`],
                    ['events', t({ ctx: 'response stream view' })`Events`],
                  ]}
                />
              </Show>
              <button
                type="button"
                role="switch"
                aria-checked={wrap()}
                class={segmentClass(wrap())}
                onClick={() => setWrap(v => !v)}
              >
                {format(t({ ctx: 'line wrapping' })`wrap`)}
              </button>
              <span class="text-[11px] text-muted">{formatBytes(body().length)}</span>
              <span class="flex-1" />
              <input
                type="search"
                aria-label={findLabel(props.what)}
                placeholder={format(t`Find in body`)}
                class="w-36 rounded border border-bdr-subtle bg-transparent px-1.5 py-0.5 text-[11px] focus:border-brand focus:outline-none"
                value={find()}
                data-testid={`${props.what}-find`}
                onInput={event => setFind(event.currentTarget.value)}
              />
              <Show when={find()}>
                <span class="text-[11px] text-muted" data-testid={`${props.what}-find-count`}>
                  {matchCountText(matches())}
                </span>
              </Show>
            </div>
            <Show when={sse() && stream() === 'events'}>
              <SseEventsTable body={body()} find={find()} />
            </Show>
            <Show when={sse() && stream() === 'assembled'}>
              <Show
                when={props.assembled}
                fallback={<TextBody text={body()} find={find()} wrap={wrap()} />}
              >
                {assembled => <JsonTree value={assembled()} openTo={3} find={find()} />}
              </Show>
            </Show>
            <Show when={!sse()}>
              <Show
                when={mode() === 'tree' && parsed().ok}
                fallback={<TextBody text={shownText()} find={find()} wrap={wrap()} />}
              >
                <JsonTree value={(parsed() as { value: unknown }).value} openTo={2} find={find()} />
              </Show>
            </Show>
          </Show>
        </div>
      )}
    </Show>
  );
}
