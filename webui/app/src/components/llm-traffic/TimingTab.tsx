/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Timing tab (specs/LLM-Traffic-Visualizer.md LTV-AREQ4): the call as a
 * bar (sent → waiting → streaming → end), the neighbouring exchanges on the
 * same axis, the usage and cost table and the call's facts.
 */

import { createMemo, For, Show, type JSX } from 'solid-js';

import type { LlmTrafficExchangeDetail } from '@agent-harbor/rest-client';

import { formatClock } from '~/viewmodel/llm-traffic-vm';
import {
  formatBytes,
  formatCost,
  formatSeconds,
  waitMs,
  type TrafficRow,
} from '~/viewmodel/llm-traffic-table';
import { laneColor } from './TrafficTable';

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
  const facts = (): [string, string][] => [
    ['started', formatClock(s().startedAtMs, props.utc)],
    [
      'first byte',
      s().respondedAtMs !== undefined
        ? `${formatClock(s().respondedAtMs, props.utc)} (+${wait() ?? 0} ms)`
        : '–',
    ],
    ['ended', formatClock(s().endedAtMs, props.utc)],
    ['precision', s().timingPrecision === 's' ? 'seconds (a legacy recording)' : 'milliseconds'],
    ['route', `${s().method} ${s().route}`],
    ['transport', s().transport || '–'],
    ['api', s().api],
    ['model', s().model ?? '–'],
    [
      'bytes',
      `request ${formatBytes(s().requestBytes)} · response ${formatBytes(s().responseBytes)}`,
    ],
    ['redactions', String(s().redactions)],
    ['account', s().account ?? '–'],
    ['exchange', s().id],
  ];
  return (
    <div class="flex flex-col gap-3 p-2 text-xs" data-testid="timing-tab">
      <section>
        <div class="mb-1 flex justify-between text-[10px] text-muted">
          <span>sent</span>
          <span>{formatSeconds(s().durationMs)}</span>
        </div>
        <div class="flex h-4 overflow-hidden rounded bg-surface-hover" aria-label="Timing bar">
          <span
            class="h-full bg-brand/80"
            style={{ width: pct(wait() ?? 0) }}
            title={`waiting ${wait() ?? '–'} ms`}
          />
          <span
            class="h-full bg-brand/35"
            style={{ width: pct(total() - (wait() ?? 0)) }}
            title="streaming"
          />
        </div>
        <div class="mt-1 flex gap-4 text-[10px] text-muted">
          <span>
            <span class="inline-block h-2 w-2 rounded-sm bg-brand/80" /> waiting{' '}
            {wait() !== undefined ? `${wait()} ms` : '–'}
          </span>
          <span>
            <span class="inline-block h-2 w-2 rounded-sm bg-brand/35" /> streaming{' '}
            {wait() !== undefined && total() ? `${total() - wait()!} ms` : '–'}
          </span>
        </div>
      </section>
      <section>
        <h3 class="mb-1 text-[10px] font-semibold uppercase tracking-wide text-muted">Around it</h3>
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
                class="flex h-5 w-full items-center gap-2 text-left hover:bg-surface-hover"
                classList={{ 'font-semibold': r.id === s().id }}
                onClick={() => props.onOpenExchange(r.id)}
              >
                <span class="w-8 flex-none text-right font-mono text-muted">#{r.seq}</span>
                <span
                  class="w-20 flex-none truncate text-[10px]"
                  style={{ color: laneColor(row.thread?.lane ?? 0) }}
                >
                  {row.thread?.label}
                </span>
                <span class="relative h-2 flex-1">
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
      <section>
        <h3 class="mb-1 text-[10px] font-semibold uppercase tracking-wide text-muted">Usage</h3>
        <table class="font-mono text-[11px]">
          <tbody>
            <For
              each={
                [
                  ['input (uncached)', usage().inputTokens],
                  ['cache read', usage().cacheReadTokens],
                  ['cache write', usage().cacheWriteTokens],
                  ['output', usage().outputTokens],
                  ['reasoning', usage().reasoningTokens],
                ] as [string, number | undefined][]
              }
            >
              {([label, value]) => (
                <Show when={value !== undefined}>
                  <tr>
                    <td class="pr-4 text-muted">{label}</td>
                    <td class="text-right tabular-nums">{value!.toLocaleString()}</td>
                  </tr>
                </Show>
              )}
            </For>
            <tr>
              <td class="pr-4 text-muted">cost (API-equivalent)</td>
              <td class="text-right tabular-nums">{formatCost(s().costUsd)}</td>
            </tr>
          </tbody>
        </table>
      </section>
      <section>
        <h3 class="mb-1 text-[10px] font-semibold uppercase tracking-wide text-muted">Facts</h3>
        <dl class="grid grid-cols-[6rem_1fr] gap-x-3 gap-y-0.5 font-mono text-[11px]">
          <For each={facts()}>
            {([label, value]) => (
              <>
                <dt class="text-muted">{label}</dt>
                <dd class="break-all">{value}</dd>
              </>
            )}
          </For>
        </dl>
      </section>
    </div>
  );
}
