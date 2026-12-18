/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call history's rows (specs/WebUI-PRD.md WCALL-AREQ7; Voice-Channel.md
 * § Records), from the hub's call records:
 *
 * - urgent calls apart from call requests, each newest first;
 * - each with its time, its Why now (an urgent call) or situation, its outcome
 *   (answered, declined, later, text, unanswered), its duration, its
 *   decisions and its verdict's state;
 * - an urgent call's "was this urgent?" mark, asked once: of an answered
 *   urgent call that has ended and has no mark yet.
 */

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import type { VoiceCallRecord, VoiceUrgentMark } from '@agent-harbor/rest-client';

/** One row of the history. */
export interface HistoryRow {
  /** The call request's or urgent call's id: `/calls/{id}` opens it. */
  id: string;
  kind: VoiceCallRecord['kind'];
  title: string;
  rangAt: Date;
  /** The urgent call's Why now, else its situation. */
  detail: string | undefined;
  /** The outcome's word, in the current locale; "Ringing" while it rings. */
  outcome: string;
  /** From the answer to the end, as "4:30"; absent for a call never answered or not ended. */
  duration: string | undefined;
  decisions: number;
  /** The last verdict's state, in words. */
  verdict: string | undefined;
  /** The last verdict's state as the hub names it (`to_confirm`, …). */
  verdictState: string | undefined;
  /** Whether to ask "Was this urgent?". */
  askMark: boolean;
  mark: VoiceUrgentMark | undefined;
}

/** The history: urgent calls apart from call requests. */
export interface History {
  urgent: HistoryRow[];
  requests: HistoryRow[];
}

/** The outcomes' words (WCALL-AREQ7's list). */
export const OUTCOME_LABEL: Record<string, Msg> = {
  answered: t({ ctx: 'call outcome' })`Answered`,
  declined: t({ ctx: 'call outcome' })`Declined`,
  later: t({ ctx: 'call outcome' })`Later`,
  text_me: t({ ctx: 'call outcome' })`Text`,
  unanswered: t({ ctx: 'call outcome' })`Unanswered`,
};

/** The outcome of a call that is still ringing. */
export const RINGING_LABEL: Msg = t({ ctx: 'call outcome' })`Ringing`;

/** An outcome's words in the current locale; an unknown outcome as the hub names it. */
export function outcomeText(outcome: string | undefined): string {
  if (!outcome) return format(RINGING_LABEL);
  const known = OUTCOME_LABEL[outcome];
  return known ? format(known) : outcome;
}

/** The verdict states' words (WCALL-AREQ5). */
export const VERDICT_LABEL: Record<string, Msg> = {
  to_confirm: t({ ctx: 'verdict state' })`To confirm`,
  confirmed: t({ ctx: 'verdict state' })`Confirmed`,
  discarded: t({ ctx: 'verdict state' })`Discarded`,
  delegated: t({ ctx: 'verdict state' })`Recorded as decided`,
  failed: t({ ctx: 'verdict state' })`Failed`,
};

/** A verdict state's words in the current locale; an unknown state as the hub names it. */
function verdictText(state: string): string {
  const known = VERDICT_LABEL[state];
  return known ? format(known) : state;
}

function time(value: string | undefined): number | undefined {
  if (value === undefined) return undefined;
  const ms = Date.parse(value);
  return Number.isNaN(ms) ? undefined : ms;
}

/** `ms` as "m:ss", or "h:mm:ss" from an hour. */
export function formatDuration(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = String(total % 60).padStart(2, '0');
  return hours > 0
    ? `${hours}:${String(minutes).padStart(2, '0')}:${seconds}`
    : `${minutes}:${seconds}`;
}

/** `ms` in words, as a call's page says it: "45 s", "4 min 30 s", "1 h 2 min". */
export function formatDurationWords(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  // Abbreviated units (h, min, s), each duration one message so a
  // translation can reorder or rename them.
  if (hours > 0)
    return format(
      minutes > 0
        ? t({
            comment: 'a call duration: hours and minutes, abbreviated units',
          })`${hours} h ${minutes} min`
        : t({ comment: 'a call duration in hours, abbreviated unit' })`${hours} h`,
    );
  if (minutes > 0)
    return format(
      seconds > 0
        ? t({
            comment: 'a call duration: minutes and seconds, abbreviated units',
          })`${minutes} min ${seconds} s`
        : t({ comment: 'a call duration in minutes, abbreviated unit' })`${minutes} min`,
    );
  return format(t({ comment: 'a call duration in seconds, abbreviated unit' })`${seconds} s`);
}

function row(record: VoiceCallRecord): HistoryRow {
  const answered = time(record.answeredAt);
  const ended = time(record.endedAt);
  const last = record.verdicts.at(-1);
  const urgent = record.kind === 'urgent_call';
  return {
    id: record.recordId,
    kind: record.kind,
    title: record.title,
    rangAt: new Date(time(record.rangAt) ?? 0),
    detail: (urgent ? record.whyNow : undefined) ?? record.situation,
    outcome: outcomeText(record.outcome),
    duration:
      answered !== undefined && ended !== undefined ? formatDuration(ended - answered) : undefined,
    decisions: record.decisions.length,
    verdict: last ? verdictText(last.state) : undefined,
    verdictState: last?.state,
    askMark: urgent && record.outcome === 'answered' && ended !== undefined && !record.urgentMark,
    mark: record.urgentMark,
  };
}

/** The history's rows, urgent calls apart, each group newest first. */
export function callHistory(records: readonly VoiceCallRecord[]): History {
  const rows = records.map(row).sort((a, b) => b.rangAt.getTime() - a.rangAt.getTime());
  return {
    urgent: rows.filter(r => r.kind === 'urgent_call'),
    requests: rows.filter(r => r.kind === 'call_request'),
  };
}
