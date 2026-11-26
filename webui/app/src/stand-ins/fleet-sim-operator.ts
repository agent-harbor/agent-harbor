/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The simulated operator (fleet-sim.ts) as the operator reads serve them:
 * the answers per hour with who answered (G7), the attention by surface
 * (G8) and the policies codified from interviews (G9), for the fleet
 * dialog's operator timeline and its numbers (Fleet-Summary.md § The dialog
 * → Your day) and for the fixtures. The hours the simulation ran come from
 * its answers; earlier hours follow the scenario's typical day (nobody
 * answers at night or while away).
 *
 * Stand-in only.
 */

import type {
  AttentionSurface,
  BalanceSnapshot,
  PoliciesCodified,
  RemedySummary,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';
import {
  practicalLimit,
  sumAttention,
} from '@agent-harbor/webui-shared/lib/fleet-summary/operator-numbers';

import {
  awayCapacityUnused,
  awayEvidenceHolds,
  type AwayEvidence,
  awayHours,
  awaySummary,
  awayWaste,
} from '@agent-harbor/webui-shared/lib/fleet-summary/away-capacity';

import type { FleetSim, SimScenario } from './fleet-sim';
import { simBalance, simHistory, simNight, simRemedies } from './fleet-sim-balance';

/**
 * The evidence `away-capacity-unused` of the simulated week
 * (Away-Hours.md), and the remedy line it yields; `null` while it does not
 * hold. The weekly quota stands in for the accounts' weekly windows: each
 * account serves about six sessions, for about 55 % of the week.
 */
export function awayInputs(
  sim: FleetSim,
  scenario: SimScenario,
): { summary: string; evidence: AwayEvidence } | null {
  const att = { step_seconds: 3600, steps: attentionSteps(sim, scenario, 168) };
  const away = awayHours(att);
  const present = att.steps.filter(x => !away.has(x.t)).length;
  const history = simHistory(scenario, '7d', sim.now(), sim.balanceSamples());
  const evidence = awayCapacityUnused(history.samples, away, history.step_seconds, present, {
    acquisition: simBalance(sim.state()).inference,
    weeklyQuota: sim.state().accounts.length * 6 * 168 * 0.55,
  });
  const span = 7 * 86_400_000;
  return awayEvidenceHolds(evidence, span)
    ? { summary: awaySummary(evidence, span), evidence }
    : null;
}

const HOUR = 3_600_000;

/**
 * Answers the fleet manager or an automatic answer gives for each of the
 * operator's ("resolved without you"): the `limit` fleet resolves about 86 %
 * of its blocked sessions without the operator.
 */
const FOR_YOU_PER_ANSWER: Record<SimScenario, number> = {
  calm: 0.3,
  busy: 0.5,
  overloaded: 0.4,
  away: 0.5,
  limit: 6,
  'remedies-left': 6,
  capped: 0.5,
};
/** The operator's active seconds per answer: long reviews at the limit. */
const ACTIVE_PER_ANSWER: Record<SimScenario, number> = {
  calm: 1,
  busy: 1,
  overloaded: 1,
  away: 1,
  limit: 3.2,
  'remedies-left': 3.2,
  capped: 1,
};
/** Answers given without the operator in an hour: the manager answers while they are away too. */
function forYou(scenario: SimScenario, operatorAnswers: number, hourStart: number): number {
  if (simNight(scenario, hourStart)) return scenario === 'calm' ? 0 : 2;
  return Math.round(operatorAnswers * FOR_YOU_PER_ANSWER[scenario]);
}

/** Answers in an hour before the simulation ran: the scenario's pace, nobody answering at night or while away. */
function pastAnswers(scenario: SimScenario, hourStart: number): { count: number; median: number } {
  const hour = new Date(hourStart).getUTCHours();
  // The away fleet's operator kept normal days before this one; they are away now.
  if (simNight(scenario, hourStart)) return { count: 0, median: 0 };
  const base: Record<SimScenario, number> = {
    calm: 4,
    busy: 9,
    overloaded: 11,
    away: 6,
    limit: 4,
    'remedies-left': 4,
    capped: 9,
  };
  const median: Record<SimScenario, number> = {
    calm: 180,
    busy: 300,
    overloaded: 240,
    away: 300,
    limit: 600,
    'remedies-left': 600,
    capped: 300,
  };
  return {
    count: base[scenario] + (hour % 3),
    median: median[scenario] * (1 + 0.1 * (hour % 4)),
  };
}

/** The `count` hour steps ending with the hour that holds `now`. */
export function hourSteps(now: number, count: number): number[] {
  const end = Math.floor(now / HOUR) * HOUR;
  return Array.from({ length: count }, (_, i) => end - (count - 1 - i) * HOUR);
}

/** Whether the hour starting at `at` is before the simulation recorded anything. */
const beforeSim = (sim: FleetSim, at: number) =>
  at + HOUR <= (sim.history()[0]?.t ?? sim.now()) - HOUR;

export interface ResponseStep {
  t: number;
  count: number;
  median_seconds: number | null;
  p90_seconds: number | null;
  present_median_seconds: number | null;
  by_responder: { operator: number; manager: number; auto_answer: number };
}

/** G7: answers per hour over the `count` hours ending now, with who answered. */
export function responseSteps(sim: FleetSim, scenario: SimScenario, count: number): ResponseStep[] {
  const answers = sim.answers();
  return hourSteps(sim.now(), count).map(t => {
    if (beforeSim(sim, t)) {
      const past = pastAnswers(scenario, t);
      return {
        t,
        count: past.count,
        median_seconds: past.count ? past.median : null,
        p90_seconds: past.count ? past.median * 3.4 : null,
        present_median_seconds: past.count ? past.median * 0.85 : null,
        by_responder: {
          operator: past.count,
          manager: forYou(scenario, past.count, t),
          auto_answer: past.count ? 1 : 0,
        },
      };
    }
    const inStep = answers
      .filter(a => a.at >= t && a.at < t + HOUR)
      .map(a => a.seconds)
      .sort((a, b) => a - b);
    const q = (f: number) => inStep[Math.min(inStep.length - 1, Math.floor(f * inStep.length))]!;
    return {
      t,
      count: inStep.length,
      median_seconds: inStep.length ? q(0.5) : null,
      p90_seconds: inStep.length ? q(0.9) : null,
      present_median_seconds: inStep.length ? q(0.5) * 0.85 : null,
      by_responder: {
        operator: inStep.length,
        manager: forYou(scenario, inStep.length, t),
        auto_answer: inStep.length ? 1 : 0,
      },
    };
  });
}

/**
 * G8: the operator's attention per hour over the `count` hours ending now,
 * by surface, from the answers given in that hour: time in the inbox, the
 * sessions and reviews, the characters typed, the events, the words read.
 */
export function attentionSteps(
  sim: FleetSim,
  scenario: SimScenario,
  count: number,
): Array<{ t: number; surfaces: AttentionSurface[] }> {
  const answers = sim.answers();
  return hourSteps(sim.now(), count).map(t => {
    const n = beforeSim(sim, t)
      ? pastAnswers(scenario, t).count
      : answers.filter(a => a.at >= t && a.at < t + HOUR).length;
    const surface = (name: string, perAnswer: number): AttentionSurface => ({
      surface: name,
      front_end: 'webui',
      active_seconds: Math.min(3600, Math.round(n * perAnswer * ACTIVE_PER_ANSWER[scenario])),
      input_characters: { typed: n * (name === 'inbox' ? 140 : 20), dictated: 0, pasted: 0 },
      words_spoken: 0,
      input_events: {
        answer: name === 'inbox' ? n : 0,
        approve: name === 'review' ? Math.floor(n / 4) : 0,
        reject: 0,
        message: name === 'session' ? Math.floor(n / 3) : 0,
        review_comment: name === 'review' ? Math.floor(n / 5) : 0,
        interrupt: 0,
        dismiss: 0,
        remedy_accept: 0,
        other: 0,
      },
      read_words_estimated: { viewport: n * (name === 'review' ? 220 : 90), gaze: null },
    });
    return {
      t,
      surfaces: n ? [surface('inbox', 70), surface('session', 45), surface('review', 60)] : [],
    };
  });
}

/** G9: policies codified from interviews over `from`..`to`: about one a working day, more when busy. */
export function policiesCodified(
  scenario: SimScenario,
  from: number,
  to: number,
): PoliciesCodified {
  const days = Math.max(0, (to - from) / 86_400_000);
  const perDay = (
    {
      calm: 0.6,
      busy: 1.4,
      overloaded: 1,
      away: 0.3,
      limit: 2.2,
      'remedies-left': 2.2,
      capped: 1.4,
    } satisfies Record<SimScenario, number>
  )[scenario];
  const count = Math.round(days * perDay);
  const spec = Math.floor(count / 3);
  const knowledge = Math.floor(count / 4);
  return {
    count,
    by_destination: {
      behavior_file: count - spec - knowledge,
      spec,
      knowledge_base: knowledge,
    },
  };
}

/**
 * The snapshot as the hub will serve it, with the operator block's
 * `near_limit` (Remedies.md § Near the practical limit), and the remedies
 * it offers: both from the simulated week (7 days, the activity span).
 */
export function simOffer(
  sim: FleetSim,
  scenario: SimScenario,
): { snapshot: BalanceSnapshot; remedies: RemedySummary[] } {
  const snapshot = simBalance(sim.state());
  const away = awayInputs(sim, scenario);
  const remedies = simRemedies(snapshot, sim.state(), away);
  // What the away hours waste, beside the perishable surplus (Away-Hours.md § Going to waste).
  const waste = away ? awayWaste(away.evidence, 7 * 86_400_000) : null;
  if (waste) snapshot.away_waste = waste;
  const pool = snapshot.pools[0]!;
  let answers = 0;
  let forYouCount = 0;
  for (const s of responseSteps(sim, scenario, 168)) {
    answers += s.by_responder.operator;
    forYouCount += s.by_responder.manager + s.by_responder.auto_answer;
  }
  const active = sumAttention(
    { step_seconds: 3600, steps: attentionSteps(sim, scenario, 168) },
    -Infinity,
    Infinity,
  ).activeSeconds;
  const limit = practicalLimit({
    operatorBinds: pool.state.split('+').includes('operator'),
    answers,
    forYou: forYouCount,
    activeSeconds: active,
    spanMs: 7 * 86_400_000,
    remedies,
  });
  if (snapshot.operator) snapshot.operator.near_limit = limit.state;
  return { snapshot, remedies };
}
