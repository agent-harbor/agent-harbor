/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The operator's numbers (specs/Fleet-Balance/Fleet-Summary.md § The
 * dialog → Your day): what the operator put in and took out of Agent Harbor
 * over a window, summed from the same reads the Prometheus metrics export
 * (Fleet-Observability.md § 5.2), so the dialog and a dashboard agree:
 *
 * | Number          | Read | Metric                                                         |
 * | --------------- | ---- | -------------------------------------------------------------- |
 * | Active time     | G8   | `ah_operator_surface_active_seconds_total`                     |
 * | Input           | G8   | `ah_operator_input_characters_total{mode=typed,dictated}`      |
 * | Words read      | G8   | `ah_operator_read_words_estimated_total` (viewport and gaze)   |
 * | Your answers    | G7   | `ah_operator_responses_total{exit=answered,responder=operator}`|
 * | Answered for you| G7   | the same, `responder` `manager` and `auto_answer`              |
 * | Policies        | G9   | `ah_operator_policies_codified_total`                          |
 *
 * Pure.
 */

import type { OperatorAttention, OperatorHistory } from './model.js';

export interface AttentionTotals {
  activeSeconds: number;
  /** Characters typed and dictated (pasting is not the operator's effort). */
  characters: number;
  /** Words read, estimated: the viewport method plus the gaze method where enabled. */
  wordsRead: number;
  /** Whether any of the reading came from gaze. */
  gaze: boolean;
}

/** G8 summed over the steps that start in `[from, to)`. */
export function sumAttention(att: OperatorAttention, from: number, to: number): AttentionTotals {
  const out: AttentionTotals = { activeSeconds: 0, characters: 0, wordsRead: 0, gaze: false };
  for (const step of att.steps) {
    if (step.t < from || step.t >= to) continue;
    for (const s of step.surfaces) {
      out.activeSeconds += s.active_seconds;
      out.characters += s.input_characters.typed + s.input_characters.dictated;
      out.wordsRead += (s.read_words_estimated.viewport ?? 0) + (s.read_words_estimated.gaze ?? 0);
      if (s.read_words_estimated.gaze !== null) out.gaze = true;
    }
  }
  return out;
}

/** G7 summed over the steps that start in `[from, to)`: the operator's answers, and the answers given for them. */
export function sumResponses(
  history: OperatorHistory,
  from: number,
  to: number,
): { answers: number; forYou: number } {
  let answers = 0;
  let forYou = 0;
  for (const r of history.by_responder) {
    if (r.t < from || r.t >= to) continue;
    answers += r.operator;
    forYou += r.manager + r.auto_answer;
  }
  return { answers, forYou };
}

/** Active seconds per hour of each surface over `[from, to)`, the busiest surfaces first. */
export function surfaceHours(
  att: OperatorAttention,
  from: number,
  to: number,
): Array<{ surface: string; total: number; byStep: Map<number, number> }> {
  const bySurface = new Map<string, Map<number, number>>();
  for (const step of att.steps) {
    if (step.t < from || step.t >= to) continue;
    for (const s of step.surfaces) {
      const m = bySurface.get(s.surface) ?? new Map<number, number>();
      m.set(step.t, (m.get(step.t) ?? 0) + s.active_seconds);
      bySurface.set(s.surface, m);
    }
  }
  return [...bySurface.entries()]
    .map(([surface, byStep]) => ({
      surface,
      byStep,
      total: [...byStep.values()].reduce((a, b) => a + b, 0),
    }))
    .sort((a, b) => b.total - a.total);
}

/** "12.4k", "830", "1.2M". */
export function fmtCount(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1).replace(/\.0$/, '')}M`;
  if (n >= 10_000) return `${Math.round(n / 1000)}k`;
  if (n >= 1000) return `${(n / 1000).toFixed(1).replace(/\.0$/, '')}k`;
  return String(Math.round(n));
}

/**
 * "Resolved without you" at or above this share of the span's answered
 * items is high autonomy (`fleet.balance.operator.near-limit-autonomy`).
 */
export const NEAR_LIMIT_AUTONOMY = 0.8;
/** Fewer answered items than this over the span say nothing about the share. */
export const NEAR_LIMIT_MIN_ANSWERED = 20;
/**
 * Active hours a week that are already a full load for one person
 * (`fleet.balance.operator.healthy-active-hours`, per 7 days, scaled to the
 * span); at the prior 40 active minutes per present hour
 * (Balance-Model.md § Operator supply) it is about 37 present hours.
 */
export const HEALTHY_ACTIVE_HOURS_PER_WEEK = 25;

export interface PracticalLimit {
  /** `near-practical-limit` when every condition holds, else `normal`. */
  state: 'normal' | 'near-practical-limit';
  /** Resolved without you over the span, 0..1; `null` under the minimum of answered items. */
  share: number | null;
  activeHours: number;
  /** The healthy load scaled to the span, in active hours. */
  healthyHours: number;
}

/**
 * Whether the fleet already runs close to what is practically possible
 * (specs/Fleet-Balance/Remedies.md § Near the practical limit; the operator,
 * 2026-11-25): the operator is the bottleneck, the manager and automatic
 * answers already resolve most blocked sessions without them, and they have
 * already put in a full load of active time. Then the presentations reassure
 * instead of asking the operator to answer faster.
 */
export function practicalLimit(input: {
  operatorBinds: boolean;
  answers: number;
  forYou: number;
  activeSeconds: number;
  spanMs: number;
  autonomy?: number;
  healthyHoursPerWeek?: number;
}): PracticalLimit {
  const answered = input.answers + input.forYou;
  const share = answered >= NEAR_LIMIT_MIN_ANSWERED ? input.forYou / answered : null;
  const activeHours = input.activeSeconds / 3600;
  const healthyHours =
    ((input.healthyHoursPerWeek ?? HEALTHY_ACTIVE_HOURS_PER_WEEK) * input.spanMs) /
    (7 * 86_400_000);
  const near =
    input.operatorBinds &&
    share !== null &&
    share >= (input.autonomy ?? NEAR_LIMIT_AUTONOMY) &&
    activeHours >= healthyHours;
  return { state: near ? 'near-practical-limit' : 'normal', share, activeHours, healthyHours };
}
