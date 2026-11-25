/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in data for the fleet dialog's detail nodes
 * (specs/Fleet-Balance/Fleet-Summary.md § The dialog → The tree of details),
 * whose reads are gaps today (G10 to G13): tokens per model with their
 * API-rate equivalent, sessions per project and agent, the answer-time
 * distribution, and git activity per repository and language. Deterministic
 * for its inputs, so the stand-ins, the simulation and the fixtures agree.
 * Model names, projects and repositories are synthetic.
 */

import type {
  GitActivity,
  ModelUsage,
  ResponseHistogram,
  SessionsBreakdown,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

/** The models and their share of the fleet's tokens; prices per million tokens (input, output, cache read). */
const MODELS: Array<{
  model: string;
  provider: string;
  billing: 'subscription' | 'api';
  share: number;
  price: [number, number, number];
  cacheShare: number;
}> = [
  {
    model: 'claude-opus-4',
    provider: 'anthropic',
    billing: 'subscription',
    share: 0.46,
    price: [15, 75, 1.5],
    cacheShare: 0.72,
  },
  {
    model: 'claude-sonnet-4',
    provider: 'anthropic',
    billing: 'subscription',
    share: 0.38,
    price: [3, 15, 0.3],
    cacheShare: 0.66,
  },
  {
    model: 'claude-haiku-4',
    provider: 'anthropic',
    billing: 'subscription',
    share: 0.1,
    price: [1, 5, 0.1],
    cacheShare: 0.4,
  },
  {
    model: 'gpt-5-codex',
    provider: 'openai',
    billing: 'api',
    share: 0.06,
    price: [1.25, 10, 0.125],
    cacheShare: 0.5,
  },
];

/** G10: each model's tokens over `seconds` at a mean rate `meanRate`, and its rate now. */
export function modelUsage(meanRate: number, rateNow: number, seconds: number): ModelUsage[] {
  return MODELS.map(m => {
    const total = meanRate * seconds * m.share;
    const output = total * 0.18;
    const inputAll = total - output;
    const cacheRead = inputAll * m.cacheShare;
    const cacheWrite = inputAll * 0.05;
    const input = inputAll - cacheRead - cacheWrite;
    const usd =
      (input * m.price[0] +
        output * m.price[1] +
        cacheRead * m.price[2] +
        cacheWrite * m.price[0] * 1.25) /
      1_000_000;
    return {
      model: m.model,
      provider: m.provider,
      billing: m.billing,
      tokens_per_sec_now: Math.round(rateNow * m.share),
      input_tokens: Math.round(input),
      output_tokens: Math.round(output),
      cache_read_tokens: Math.round(cacheRead),
      cache_write_tokens: Math.round(cacheWrite),
      api_rate_equivalent_usd: Math.round(usd * 100) / 100,
    };
  });
}

/**
 * The subscriptions' cost over `seconds`: four plans at $200 a month,
 * prorated to the window (price × days / 30.44), as the recorded cost
 * inputs would give it (Fleet-Economics.md).
 */
export function subscriptionCost(seconds: number): number {
  return Math.round(4 * 200 * (seconds / 86_400 / 30.44) * 100) / 100;
}

const PROJECTS = ['agent-harbor', 'web-portal', 'infra-config'];
const AGENTS = ['claude', 'codex'];

/** G11: `working` and `waiting` spread over the projects and agents, the first project busiest. */
export function sessionsBreakdown(working: number, waiting: number): SessionsBreakdown {
  const weights = [0.5, 0.2, 0.15, 0.08, 0.05, 0.02];
  const split = (n: number) => {
    const raw = weights.map(w => Math.floor(n * w));
    let left = n - raw.reduce((a, b) => a + b, 0);
    for (let i = 0; left > 0; i = (i + 1) % raw.length, left--) raw[i]!++;
    return raw;
  };
  const w = split(working);
  const q = split(waiting);
  const groups: SessionsBreakdown['groups'] = [];
  let k = 0;
  for (const project of PROJECTS)
    for (const agent of AGENTS) {
      groups.push({ project, agent, working: w[k]!, waiting: q[k]! });
      k++;
    }
  return { groups: groups.filter(g => g.working + g.waiting > 0) };
}

/** The `ah_operator_response_seconds` buckets (Fleet-Observability.md § 5.2). */
export const RESPONSE_BUCKETS = [
  15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 14400, 28800, 86400,
];

/** G12: `count` answers spread log-normally around `medianSeconds` into the buckets. */
export function responseHistogram(
  count: number,
  medianSeconds: number,
  windowSeconds: number,
): ResponseHistogram {
  const sigma = 0.9;
  const cdf = (x: number) => {
    const z = (Math.log(x) - Math.log(Math.max(1, medianSeconds))) / (sigma * Math.SQRT2);
    // erf, Abramowitz and Stegun 7.1.26
    const t = 1 / (1 + 0.3275911 * Math.abs(z));
    const y =
      1 -
      ((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t + 0.254829592) *
        t *
        Math.exp(-z * z);
    return 0.5 * (1 + Math.sign(z) * y);
  };
  let prev = 0;
  const buckets: ResponseHistogram['buckets'] = RESPONSE_BUCKETS.map(le => {
    const c = cdf(le);
    const n = Math.round(count * (c - prev));
    prev = c;
    return { le, count: n };
  });
  buckets.push({ le: null, count: Math.max(0, Math.round(count * (1 - prev))) });
  return { window_seconds: windowSeconds, buckets };
}

const REPOS: Array<{ repository: string; share: number; languages: Array<[string, number]> }> = [
  {
    repository: 'agent-harbor',
    share: 0.62,
    languages: [
      ['Rust', 0.55],
      ['TypeScript', 0.3],
      ['Markdown', 0.15],
    ],
  },
  {
    repository: 'web-portal',
    share: 0.28,
    languages: [
      ['TypeScript', 0.7],
      ['CSS', 0.15],
      ['Markdown', 0.15],
    ],
  },
  {
    repository: 'infra-config',
    share: 0.1,
    languages: [
      ['Nix', 0.6],
      ['Python', 0.25],
      ['Shell', 0.15],
    ],
  },
];

/** G13: about `commitsPerDay` commits a day over `days`, each changing about 60 lines. */
export function gitActivity(commitsPerDay: number, days: number): GitActivity {
  const commits = Math.round(commitsPerDay * days);
  return {
    repositories: REPOS.map(r => {
      const c = Math.round(commits * r.share);
      const lines = c * 60;
      return {
        repository: r.repository,
        commits: c,
        by_language: r.languages.map(([language, share]) => ({
          language,
          added: Math.round(lines * share * 0.55),
          edited: Math.round(lines * share * 0.3),
          removed: Math.round(lines * share * 0.15),
        })),
      };
    }),
  };
}
