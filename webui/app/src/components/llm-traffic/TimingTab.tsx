/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Timing tab (specs/LLM-Traffic-Visualizer.md LTV-AREQ4): the call as a
 * bar (sent → waiting → streaming → end), the neighbouring exchanges on the
 * same axis, the Cost section (tokens × rate per cache category,
 * LTV-AREQ10) and the call's facts.
 */

import { createMemo, For, type JSX } from 'solid-js';

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import type { LlmTrafficExchangeDetail } from '@agent-harbor/rest-client';

import { formatClock } from '~/viewmodel/llm-traffic-vm';
import { formatBytes, formatSeconds, waitMs, type TrafficRow } from '~/viewmodel/llm-traffic-table';
import { CostSection } from './CacheBar';
import { laneColor } from './TrafficTable';

/** Milliseconds with their unit symbol, as the other timings show them. */
const millis = (ms: number): string =>
  format(t({ comment: 'a duration in milliseconds' })`${ms} ms`);

function reasoningText(tokens: number): string {
  const count = tokens.toLocaleString();
  return format(t({ comment: 'count is a token count' })`${count} tokens (in the output)`);
}

function bytesText(request: string, response: string): string {
  return format(
    t({
      comment: 'request and response are byte sizes such as 4.2 KB',
    })`request ${request} · response ${response}`,
  );
}

function waitingTitle(ms: number | undefined): string {
  const wait = ms ?? '–';
  return format(t({ comment: 'wait is milliseconds or a dash' })`waiting ${wait} ms`);
}

export function TimingTab(props: {
  detail: LlmTrafficExchangeDetail;
  row: TrafficRow | undefined;
  rows: readonly TrafficRow[];
  utc: boolean;
  onOpenExchange: (id: string) => void;
}): JSX.Element {
  const s = () => props.detail.summary;
  const total = () => s().durationMs ?? 0;
  const wait = () => waitMs(s());
  const pct = (ms: number) => (total() > 0 ? `${Math.max(0.5, (ms / total()) * 100)}%` : '0%');
  // The neighbours: the exchanges that overlap this one, and the previous and
  // next of its thread, on one axis.
  const neighbours = createMemo(() => {
    const me = s();
    const start = me.startedAtMs ?? 0;
    const end = me.endedAtMs ?? start;
    const picked = props.rows.filter(row => {
      const r = row.summary;
      if (r.id === me.id) return true;
      if (r.id === props.row?.previousId || r.id === props.row?.nextId) return true;
      const rs = r.startedAtMs ?? 0;
      const re = r.endedAtMs ?? rs;
      return rs < end && re > start && r.inference;
    });
    const from = Math.min(...picked.map(row => row.summary.startedAtMs ?? start));
    const to = Math.max(
      ...picked.map(row => row.summary.endedAtMs ?? row.summary.startedAtMs ?? end),
    );
    return { rows: picked.slice(0, 12), from, span: Math.max(1, to - from) };
  });
  const usage = () => s().usage ?? {};
  // Each fact: its label, its value, and whether the value is data (a route,
  // a model, an id), drawn left to right in any locale.
  const facts = (): [Msg, string, boolean][] => [
    [t({ ctx: 'timing fact' })`started`, formatClock(s().startedAtMs, props.utc), true],
    [
      t({ ctx: 'timing fact' })`first byte`,
      s().respondedAtMs !== undefined
        ? (() => {
            const clock = formatClock(s().respondedAtMs, props.utc);
            const ms = wait() ?? 0;
            return format(
              t({
                comment: 'clock is the time of the first byte; ms the wait before it',
              })`${clock} (+${ms} ms)`,
            );
          })()
        : '–',
      true,
    ],
    [t({ ctx: 'timing fact' })`ended`, formatClock(s().endedAtMs, props.utc), true],
    [
      t({ ctx: 'timing fact' })`precision`,
      s().timingPrecision === 's'
        ? format(t`seconds (a legacy recording)`)
        : format(t`milliseconds`),
      false,
    ],
    [t({ ctx: 'timing fact' })`route`, `${s().method} ${s().route}`, true],
    [t({ ctx: 'timing fact' })`transport`, s().transport || '–', true],
    [t({ ctx: 'timing fact' })`api`, s().api, true],
    ...(usage().reasoningTokens !== undefined
      ? ([
          [t({ ctx: 'timing fact' })`reasoning`, reasoningText(usage().reasoningTokens!), false],
        ] as [Msg, string, boolean][])
      : []),
    [t({ ctx: 'timing fact' })`model`, s().model ?? '–', true],
    [
      t({ ctx: 'timing fact' })`bytes`,
      bytesText(formatBytes(s().requestBytes), formatBytes(s().responseBytes)),
      false,
    ],
    [t({ ctx: 'timing fact' })`redactions`, String(s().redactions), true],
    [t({ ctx: 'timing fact' })`account`, s().account ?? '–', true],
    [t({ ctx: 'timing fact' })`exchange`, s().id, true],
  ];
  return (
    <div class="flex flex-col gap-3 p-2 text-xs" data-testid="timing-tab">
      <section>
        <div class="mb-1 flex justify-between text-[11px] text-muted">
          <span>{format(t({ ctx: 'timing' })`sent`)}</span>
          <span>{formatSeconds(s().durationMs)}</span>
        </div>
        <div
          class="flex h-4 overflow-hidden rounded bg-surface-hover"
          aria-label={format(t`Timing bar`)}
        >
          <span
            class="h-full bg-brand/80"
            style={{ width: pct(wait() ?? 0) }}
            title={waitingTitle(wait())}
          />
          <span
            class="h-full bg-brand/35"
            style={{ width: pct(total() - (wait() ?? 0)) }}
            title={format(t({ ctx: 'timing' })`streaming`)}
          />
        </div>
        <div class="mt-1 flex gap-4 text-[11px] text-muted">
          <span>
            <span class="inline-block h-2 w-2 rounded-sm bg-brand/80" />{' '}
            {format(t({ ctx: 'timing' })`waiting`)} {wait() !== undefined ? millis(wait()!) : '–'}
          </span>
          <span>
            <span class="inline-block h-2 w-2 rounded-sm bg-brand/35" />{' '}
            {format(t({ ctx: 'timing' })`streaming`)}{' '}
            {wait() !== undefined && total() ? millis(total() - wait()!) : '–'}
          </span>
        </div>
      </section>
      <section>
        <h3 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
          {format(t`Around it`)}
        </h3>
        <For each={neighbours().rows}>
          {row => {
            const r = row.summary;
            const left = () =>
              (((r.startedAtMs ?? neighbours().from) - neighbours().from) / neighbours().span) *
              100;
            const width = () =>
              Math.max(
                0.8,
                (((r.endedAtMs ?? r.startedAtMs ?? 0) - (r.startedAtMs ?? 0)) / neighbours().span) *
                  100,
              );
            return (
              <button
                type="button"
                class="flex h-5 w-full items-center gap-2 text-start hover:bg-surface-hover"
                classList={{ 'font-semibold': r.id === s().id }}
                onClick={() => props.onOpenExchange(r.id)}
              >
                <span class="w-8 flex-none text-end font-mono text-muted">#{r.seq}</span>
                <span
                  class="w-20 flex-none truncate text-[11px]"
                  style={{ color: laneColor(row.thread?.lane ?? 0) }}
                >
                  {row.thread?.label}
                </span>
                {/* A time axis: it runs left to right in any locale. */}
                <span class="relative h-2 flex-1" dir="ltr">
                  <span
                    class="absolute h-2 rounded-sm"
                    style={{
                      left: `${left()}%`,
                      width: `${width()}%`,
                      'background-color': laneColor(row.thread?.lane ?? 0),
                      opacity: r.id === s().id ? 1 : 0.5,
                    }}
                  />
                </span>
              </button>
            );
          }}
        </For>
      </section>
      <CostSection summary={s()} />
      <section>
        <h3 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
          {format(t({ ctx: 'traffic heading' })`Facts`)}
        </h3>
        <dl class="grid grid-cols-[6rem_1fr] gap-x-3 gap-y-0.5 font-mono text-[11px]">
          <For each={facts()}>
            {([label, value, data]) => (
              <>
                <dt class="text-muted">{format(label)}</dt>
                <dd class="break-all" dir={data ? 'ltr' : undefined}>
                  {value}
                </dd>
              </>
            )}
          </For>
        </dl>
      </section>
    </div>
  );
}
