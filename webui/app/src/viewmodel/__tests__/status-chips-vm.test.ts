/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Status-row chips ViewModel tests (WPAR-AREQ1 and WPAR-AREQ2 of
 * specs/WebUI-PRD.md; SVSB-AREQ3, SVSB-AREQ6 and SVSB-AREQ10 of
 * specs/Session-Viewer-Status-Bar.md; milestone M12a of the status-row plan).
 *
 * The frames are `webui/shared/src/viewmodel/__fixtures__/usage-summary.ts`:
 * the literals the Rust tests assert for the same usage records (a total of
 * 608,200 micro-dollars, a rate of 2,494,800 an hour, 3% ctx, the by-role,
 * by-model and by-kind splits; `crates/ah-rest-server/tests/usage_summary_fixture/`
 * and `crates/ah-tui/tests/cost_meter.rs`), typed with the client's
 * `SessionUsageSummary`. Every asserted text below is a literal written here,
 * not computed from the fixture.
 *
 * Mocks, justified. The ViewModel's services are a stub: the detail watch
 * stream (`level=detail`) and the user-preferences endpoint are covered against
 * the real server by the Rust suites (`usage_summary`, `session_watch`,
 * `user_preferences`) and against the real routes by the Playwright spec
 * `status-row-parity-cost-context`, so what is tested here is what the
 * ViewModel does with frames and a preference. The stub counts every request
 * the ViewModel makes (a preference read, a preference write, a stream open),
 * which is how "no request after connecting" is asserted. Nothing else is
 * replaced: the ViewModel, the formatting and the popup builders run for real.
 *
 * Vacuity guards: each text assertion is a non-empty literal; the request
 * counts are asserted to be non-zero before they are asserted not to grow.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { SessionUsageSummary } from '@agent-harbor/rest-client';
import {
  EXPECTED,
  USAGE_FIXTURE_SESSION_ID,
  noUsageSourceSummary,
  planSessionSummary,
  replayedSessionSummary,
} from '@agent-harbor/webui-shared/viewmodel/__fixtures__/usage-summary';
import {
  API_EQUIVALENT_TOOLTIP,
  REAL_COST_TOOLTIP,
  StatusChipsVM,
  contextUsagePopup,
  withoutByModel,
  costPopup,
  formatMicroUsd,
  formatWindow,
  statusChips,
  type StatusChipsServices,
  type UsageSummaryHandlers,
} from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';

/** The stub services: records every request and exposes the stream's handlers. */
function stubServices(stored: boolean | undefined = undefined) {
  const requests = {
    preferenceReads: 0,
    preferenceWrites: [] as boolean[],
    streamOpens: [] as string[],
    streamCloses: 0,
  };
  const streams: UsageSummaryHandlers[] = [];
  let failWrites = false;
  const services: StatusChipsServices = {
    readShowRealCost: async () => {
      requests.preferenceReads += 1;
      return stored;
    },
    writeShowRealCost: async value => {
      requests.preferenceWrites.push(value);
      if (failWrites) throw new Error('503 service unavailable');
    },
    openStream: (sessionId, handlers) => {
      requests.streamOpens.push(sessionId);
      streams.push(handlers);
      return () => {
        requests.streamCloses += 1;
      };
    },
  };
  return {
    services,
    requests,
    /** The handlers of the latest stream. */
    stream: () => streams[streams.length - 1]!,
    failWrites: (value: boolean) => {
      failWrites = value;
    },
  };
}

/** Lets the ViewModel's pending promises settle. */
const settle = async () => {
  for (let i = 0; i < 5; i += 1) await Promise.resolve();
};

/** A connected ViewModel that received `first`. */
async function connected(stored: boolean | undefined, first: SessionUsageSummary | null) {
  const stub = stubServices(stored);
  const vm = new StatusChipsVM(stub.services);
  vm.connect(USAGE_FIXTURE_SESSION_ID);
  await settle();
  if (first) stub.stream().onSnapshot(first);
  return { vm, ...stub };
}

const texts = (vm: StatusChipsVM) => vm.chips.map(chip => `${chip.id}=${chip.text}`);

describe('the chips (WPAR-AREQ1, WPAR-AREQ2)', () => {
  it('shows cost, spending rate and context in the status row order, in the real figure', async () => {
    const { vm } = await connected(undefined, replayedSessionSummary());
    expect(texts(vm)).toEqual(['cost=$0.61', 'rate=$2.49/h', 'context=3% ctx']);
  });

  it('marks the real figure with ~ when the summary says it is approximate, and only that one', async () => {
    const { vm } = await connected(true, planSessionSummary());
    expect(texts(vm)).toEqual(['cost=~$0.41', 'rate=~$1.80/h', 'context=3% ctx']);

    await vm.setShowRealCost(false);
    // The API-equivalent figure is never approximate.
    expect(texts(vm)).toEqual(['cost=$0.61 API', 'rate=$2.49/h API', 'context=3% ctx']);
  });

  it('shows no ~ when realApproximate is false (negative control)', async () => {
    const summary = replayedSessionSummary();
    expect(summary.cost.realApproximate).toBe(false);
    const { vm } = await connected(true, summary);
    expect(vm.chips.map(chip => chip.text).join(' ')).not.toContain('~');
  });

  it('the checkbox switches both chips and writes show_real_cost', async () => {
    const { vm, requests } = await connected(true, planSessionSummary());
    expect(texts(vm).slice(0, 2)).toEqual(['cost=~$0.41', 'rate=~$1.80/h']);

    await vm.setShowRealCost(false);
    expect(texts(vm).slice(0, 2)).toEqual(['cost=$0.61 API', 'rate=$2.49/h API']);
    expect(requests.preferenceWrites).toEqual([false]);

    await vm.toggleShowRealCost();
    expect(texts(vm).slice(0, 2)).toEqual(['cost=~$0.41', 'rate=~$1.80/h']);
    expect(requests.preferenceWrites).toEqual([false, true]);
  });

  it('a viewer with the preference unset sees the real figure (negative control)', async () => {
    const { vm } = await connected(undefined, planSessionSummary());
    expect(vm.state.showRealCost).toBe(true);
    expect(texts(vm).slice(0, 2)).toEqual(['cost=~$0.41', 'rate=~$1.80/h']);
  });

  it('reads a stored false and shows the API-equivalent figure from the first frame', async () => {
    const { vm } = await connected(false, planSessionSummary());
    await settle();
    expect(vm.state.showRealCost).toBe(false);
    expect(texts(vm).slice(0, 2)).toEqual(['cost=$0.61 API', 'rate=$2.49/h API']);
  });

  it('a click made before the stored choice arrived is not overwritten by it', async () => {
    const stub = stubServices(true);
    const vm = new StatusChipsVM(stub.services);
    vm.connect(USAGE_FIXTURE_SESSION_ID);
    // The read has not resolved yet: the viewer clears the checkbox.
    await vm.setShowRealCost(false);
    await settle();
    expect(vm.state.showRealCost).toBe(false);
  });

  it('N% ctx follows the frames, and reads 0% ctx before the first main request', async () => {
    const { vm, stream } = await connected(undefined, replayedSessionSummary());
    expect(vm.chips[2]!.text).toBe('3% ctx');

    const busy = replayedSessionSummary();
    busy.context = { ...busy.context!, percent: 91, tokens: 910_000 };
    stream().onSnapshot(busy);
    expect(vm.chips[2]!.text).toBe('91% ctx');

    const { context: _gone, ...fresh } = replayedSessionSummary({ requests: 0 });
    stream().onSnapshot(fresh as SessionUsageSummary);
    expect(vm.chips[2]!.text).toBe('0% ctx');
  });

  it('shows no chip without a usage source, nor before a frame', async () => {
    const before = await connected(undefined, null);
    expect(before.vm.chips).toEqual([]);
    expect(before.vm.costPopup).toBeNull();
    expect(before.vm.contextPopup).toBeNull();

    const without = await connected(undefined, noUsageSourceSummary());
    expect(without.vm.chips).toEqual([]);
    expect(without.vm.costPopup).toBeNull();
    expect(without.vm.contextPopup).toBeNull();
    // The summary's zero figures are never drawn as `$0.00` chips.
    expect(statusChips(noUsageSourceSummary(), true)).toEqual([]);
  });

  it('a new frame replaces the whole state', async () => {
    const { vm, stream } = await connected(true, replayedSessionSummary());
    expect(vm.state.summary?.cost.byModel).toHaveLength(3);
    expect(vm.contextPopup?.compactions).toHaveLength(1);

    // The next frame has fewer rows, no compaction and no context: nothing of
    // the first survives.
    const next = replayedSessionSummary({ requests: 1 });
    next.cost = { ...next.cost, byModel: [next.cost.byModel[1]!], realMicroUsd: 112_800 };
    delete next.context;
    stream().onSnapshot(next);
    expect(vm.state.summary).toEqual(next);
    expect(vm.costPopup?.breakdowns[0]!.rows).toHaveLength(1);
    expect(vm.contextPopup?.compactions).toEqual([]);
    expect(vm.contextPopup?.occupancy).toBeNull();
    expect(texts(vm)).toEqual(['cost=$0.11', 'rate=$2.49/h', 'context=0% ctx']);
  });

  it('computes no dollar or percentage itself: it shows what the frame carries', async () => {
    // A frame whose parts disagree with its totals: the chips show the totals,
    // as the server stated them, and the percent the server stated.
    const odd = replayedSessionSummary();
    odd.cost = { ...odd.cost, realMicroUsd: 1_234_560_000 };
    odd.rate = { ...odd.rate, realMicroUsdPerHour: 7_000_000 };
    odd.context = { ...odd.context!, percent: 7 };
    const { vm } = await connected(true, odd);
    expect(texts(vm)).toEqual(['cost=$1,234.56', 'rate=$7.00/h', 'context=7% ctx']);
    // Its parts are not summed into the chip, and the percent is not derived from
    // `tokens` over `window.tokens` (33,400 of 1,000,000 is 3%).
    expect(vm.state.summary?.context?.percent).toBe(7);
  });
});

describe('requests (the page does not poll)', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('issues one preference read and one stream open on connecting, and nothing afterwards', async () => {
    const { vm, requests, stream } = await connected(true, replayedSessionSummary());
    expect(requests.preferenceReads).toBe(1);
    expect(requests.streamOpens).toEqual([USAGE_FIXTURE_SESSION_ID]);
    const afterConnecting = JSON.stringify(requests);

    // A simulated hour of fake time, with frames arriving: still nothing is asked.
    for (let minute = 0; minute < 60; minute += 1) {
      stream().onSnapshot(replayedSessionSummary({ asOfMs: 1_794_312_000_000 + minute * 60_000 }));
      await vi.advanceTimersByTimeAsync(60_000);
    }
    expect(JSON.stringify(requests)).toBe(afterConnecting);
    expect(vi.getTimerCount()).toBe(0);
    expect(vm.chips).toHaveLength(3);
  });

  it('a read of the popups or chips asks the server nothing either', async () => {
    const { vm, requests } = await connected(true, replayedSessionSummary());
    const before = JSON.stringify(requests);
    void vm.chips;
    void vm.costPopup;
    void vm.contextPopup;
    expect(JSON.stringify(requests)).toBe(before);
  });
});

describe('the stream', () => {
  it('closes with the page, and a late frame of the closed stream changes nothing', async () => {
    const { vm, requests, stream } = await connected(true, replayedSessionSummary());
    const handlers = stream();
    vm.dispose();
    expect(requests.streamCloses).toBe(1);
    expect(vm.chips).toEqual([]);
    handlers.onSnapshot(replayedSessionSummary());
    expect(vm.chips).toEqual([]);
  });

  it('opens the stream of the new session and forgets the old summary on a session switch', async () => {
    const stub = stubServices(true);
    const vm = new StatusChipsVM(stub.services);
    vm.connect('ses-a');
    const first = stub.stream();
    first.onSnapshot(replayedSessionSummary({ sessionId: 'ses-a' }));
    vm.connect('ses-b');
    expect(stub.requests.streamOpens).toEqual(['ses-a', 'ses-b']);
    expect(stub.requests.streamCloses).toBe(1);
    expect(vm.chips).toEqual([]);
    // The first session's stream, closed, cannot reach the second's state.
    first.onSnapshot(replayedSessionSummary({ sessionId: 'ses-a' }));
    expect(vm.chips).toEqual([]);
  });

  it('keeps the last summary while reconnecting, and says when the browser gave up', async () => {
    const { vm, stream } = await connected(true, replayedSessionSummary());
    stream().onError?.(false);
    expect(vm.state.status).toBe('reconnecting');
    expect(vm.chips).toHaveLength(3);

    stream().onSnapshot(replayedSessionSummary());
    expect(vm.state.status).toBe('live');

    stream().onError?.(true);
    expect(vm.state.status).toBe('closed');
    expect(texts(vm)).toEqual(['cost=$0.61', 'rate=$2.49/h', 'context=3% ctx']);
  });

  it('a level=detail change replaces each field it names and keeps the rest', async () => {
    const { vm, stream } = await connected(true, replayedSessionSummary());
    const before = vm.state.summary!;
    stream().onChange({
      asOfMs: before.asOfMs + 60_000,
      rate: { ...before.rate, realMicroUsdPerHour: 0, apiEquivalentMicroUsdPerHour: 0 },
    });
    expect(vm.state.summary!.cost).toEqual(before.cost);
    expect(vm.state.summary!.asOfMs).toBe(before.asOfMs + 60_000);
    expect(texts(vm)).toEqual(['cost=$0.61', 'rate=$0.00/h', 'context=3% ctx']);
  });

  it('a change before the snapshot has no summary to change and is ignored', async () => {
    const { vm, stream } = await connected(true, null);
    stream().onChange({ asOfMs: 1 });
    expect(vm.state.summary).toBeNull();
    expect(vm.chips).toEqual([]);
  });

  it('shows no chip and does not throw when no stream can be opened', async () => {
    const stub = stubServices(true);
    stub.services.openStream = () => {
      throw new Error('EventSource is not available');
    };
    const vm = new StatusChipsVM(stub.services);
    expect(() => vm.connect(USAGE_FIXTURE_SESSION_ID)).not.toThrow();
    expect(vm.state.status).toBe('closed');
    expect(vm.chips).toEqual([]);
  });

  it('notifies subscribers on every change and stops after the unsubscribe', async () => {
    const stub = stubServices(true);
    const vm = new StatusChipsVM(stub.services);
    const seen: string[] = [];
    const unsubscribe = vm.subscribe(() => seen.push(vm.state.status));
    vm.connect(USAGE_FIXTURE_SESSION_ID);
    stub.stream().onSnapshot(replayedSessionSummary());
    expect(seen).toEqual(['connecting', 'live']);
    unsubscribe();
    stub.stream().onSnapshot(replayedSessionSummary());
    expect(seen).toHaveLength(2);
  });
});

describe('the preference write', () => {
  it('puts the old choice back and says so when the write is refused', async () => {
    const { vm, failWrites } = await connected(true, planSessionSummary());
    failWrites(true);
    await vm.setShowRealCost(false);
    expect(vm.state.showRealCost).toBe(true);
    expect(vm.state.preferenceError).toBe('Could not save Show real cost: 503 service unavailable');
    expect(texts(vm).slice(0, 2)).toEqual(['cost=~$0.41', 'rate=~$1.80/h']);

    failWrites(false);
    await vm.setShowRealCost(false);
    expect(vm.state.showRealCost).toBe(false);
    expect(vm.state.preferenceError).toBeNull();
  });

  it('keeps the default when the read fails', async () => {
    const stub = stubServices();
    stub.services.readShowRealCost = async () => {
      throw new Error('offline');
    };
    const vm = new StatusChipsVM(stub.services);
    vm.connect(USAGE_FIXTURE_SESSION_ID);
    stub.stream().onSnapshot(replayedSessionSummary());
    await settle();
    expect(vm.state.showRealCost).toBe(true);
    expect(vm.chips[0]!.text).toBe('$0.61');
  });
});

describe('formatting', () => {
  it('writes micro-dollars as the status row writes dollars', () => {
    expect(formatMicroUsd(0)).toBe('$0.00');
    expect(formatMicroUsd(4_999)).toBe('$0.00');
    expect(formatMicroUsd(5_000)).toBe('$0.01');
    expect(formatMicroUsd(608_200)).toBe('$0.61');
    expect(formatMicroUsd(2_494_800)).toBe('$2.49');
    expect(formatMicroUsd(1_234_560_000)).toBe('$1,234.56');
  });

  it('writes windows as people say them', () => {
    expect(formatWindow(1_000_000)).toBe('1M');
    expect(formatWindow(200_000)).toBe('200K');
    expect(formatWindow(123_456)).toBe('123,456');
  });
});

describe('the cost popup (SVSB-AREQ6, SVSB-AREQ10, § Cost popup)', () => {
  it('shows the selected figure first and the alternative value always, each with its basis', () => {
    const real = costPopup(planSessionSummary(), true);
    expect(real.showRealCost).toBe(true);
    expect(real.figures.map(f => [f.name, f.text])).toEqual([
      ['Real cost', '~$0.41'],
      ['API-equivalent cost', '$0.61'],
    ]);
    expect(real.figures[0]!.basis).toEqual([
      'API key: real = API-equivalent (4 requests)',
      'subscription: no plan cost yet (2 requests)',
      'subscription: share of the plan price (2 requests)',
      '~: API-equivalent where no real cost is known',
    ]);
    expect(real.figures[1]!.basis).toEqual(['list prices, table 2026-11-10.1']);
    // WUI-AREQ1: the real figure is the subscription-equivalent one, the other is
    // labelled as an API-rate equivalent, each name with its tooltip.
    expect(real.figures.map(f => f.title)).toEqual([REAL_COST_TOOLTIP, API_EQUIVALENT_TOOLTIP]);
    expect(REAL_COST_TOOLTIP).toMatch(/^Subscription-equivalent: .*share of the plan's price/);
    expect(API_EQUIVALENT_TOOLTIP).toMatch(/^API-rate equivalent: .*API list prices/);

    const api = costPopup(planSessionSummary(), false);
    expect(api.showRealCost).toBe(false);
    expect(api.figures.map(f => [f.name, f.text])).toEqual([
      ['API-equivalent cost', '$0.61'],
      ['Real cost', '~$0.41'],
    ]);
  });

  it('shows the spending rate in both figures and the sparkline of the shown one', () => {
    const popup = costPopup(planSessionSummary(), true);
    expect(popup.rate.heading).toBe('Spending rate (last 5 min)');
    expect(popup.rate.rows).toEqual([
      { label: 'Real cost', value: '~$1.80/h', title: REAL_COST_TOOLTIP },
      { label: 'API-equivalent cost', value: '$2.49/h', title: API_EQUIVALENT_TOOLTIP },
    ]);
    // The history of the real figure is the one the fixture carries for it.
    expect(popup.rate.history).toEqual(planSessionSummary().rate.history.realMicroUsdPerHour);
    expect(popup.rate.history).toHaveLength(11);

    const api = costPopup(replayedSessionSummary(), false);
    expect(api.rate.history).toEqual(
      replayedSessionSummary().rate.history.apiEquivalentMicroUsdPerHour,
    );
  });

  it('breaks the cost down by model, role, token kind and account with the Rust fixture splits', () => {
    const popup = costPopup(replayedSessionSummary(), true);
    const [byModel, byRole, byKind, byAccount] = popup.breakdowns;
    expect(byModel!.heading).toBe('By model');
    expect(byModel!.rows).toEqual([
      { label: 'Haiku 4.5', title: 'claude-haiku-4-5', value: '$0.00' },
      { label: 'Opus 5.5', title: 'claude-opus-5-5', value: '$0.56' },
      { label: 'Sonnet 5.5', title: 'claude-sonnet-5-5', value: '$0.05' },
    ]);
    expect(byRole!.rows).toEqual([
      { label: 'Auxiliary calls', value: '$0.00' },
      { label: 'Compaction', value: '$0.08' },
      { label: 'Main conversation', value: '$0.48' },
      { label: 'Subagents', value: '$0.05' },
    ]);
    expect(byKind!.heading).toBe('By token kind (API-equivalent)');
    expect(byKind!.title).toBe(API_EQUIVALENT_TOOLTIP);
    // In the real figure the other sections are unlabelled and carry no API tooltip.
    expect([byRole!.heading, byAccount!.heading]).toEqual(['By role', 'By account']);
    expect(byModel!.title).toBeUndefined();
    expect(byKind!.rows).toEqual([
      { label: 'Uncached input', value: '$0.02' },
      { label: 'Cache reads', value: '$0.01' },
      { label: '5-minute cache writes', value: '$0.29' },
      { label: '1-hour cache writes', value: '$0.10' },
      { label: 'Output', value: '$0.19' },
    ]);
    expect(byAccount!.rows).toEqual([{ label: 'work-api', value: '$0.61' }]);
    expect(popup.notes).toEqual([]);
    expect(popup.lineage).toBeNull();
  });

  it('shows the by-kind rows that only appear when there are any, the lineage and the notes', () => {
    const summary = replayedSessionSummary({ partial: true, estimated: true, unpricedRequests: 1 });
    summary.cost = {
      ...summary.cost,
      providerReportedMicroUsd: 20_000,
      byKind: { ...summary.cost.byKind, cacheWriteDefault: 10_000, webSearch: 30_000 },
      lineage: {
        apiEquivalentMicroUsd: 9_900_000,
        realMicroUsd: 9_900_000,
        sessions: 2,
        partial: true,
      },
    };
    const popup = costPopup(summary, true);
    expect(popup.breakdowns[2]!.rows.map(r => r.label)).toEqual([
      'Uncached input',
      'Cache reads',
      '5-minute cache writes',
      '1-hour cache writes',
      'Cache writes',
      'Output',
      'Web searches',
      'Reported by the provider',
    ]);
    expect(popup.lineage).toEqual({ label: 'Lineage (2 earlier sessions)', value: '$9.90' });
    expect(popup.lineageNote).toBe('partial: an earlier session’s cost could not be read');
    expect(popup.notes).toEqual([
      '1 request not priced (model not in the price table)',
      'Partial: some requests may be missing',
      'Estimated: a response stream was cut',
    ]);
  });

  it('labels every breakdown as API-equivalent when that figure is shown (WUI-AREQ1)', () => {
    const popup = costPopup(planSessionSummary(), false);
    expect(popup.breakdowns.map(section => [section.heading, section.title])).toEqual([
      ['By model (API-equivalent)', API_EQUIVALENT_TOOLTIP],
      ['By role (API-equivalent)', API_EQUIVALENT_TOOLTIP],
      ['By token kind (API-equivalent)', API_EQUIVALENT_TOOLTIP],
      ['By account (API-equivalent)', API_EQUIVALENT_TOOLTIP],
    ]);
    // The page's own per-model table replaces "By model" in either figure.
    for (const shown of [true, false]) {
      const headings = withoutByModel(costPopup(planSessionSummary(), shown)).breakdowns.map(
        section => section.heading,
      );
      expect(headings.some(heading => heading.startsWith('By model'))).toBe(false);
      expect(headings).toHaveLength(3);
    }
  });

  it('shows the savings against API rates, labelled, in either figure (WUI-AREQ1 item 3)', () => {
    // $0.61 API-equivalent minus ~$0.41 real; the real figure's ~ carries over.
    const savings = {
      label: 'Saved vs API rates',
      value: '~$0.20',
      title:
        'The API-equivalent cost minus the real cost: what the subscriptions saved against API rates.',
    };
    expect(costPopup(planSessionSummary(), true).savings).toEqual(savings);
    expect(costPopup(planSessionSummary(), false).savings).toEqual(savings);
    // A negative result says so in words.
    const dearer = planSessionSummary();
    dearer.cost = { ...dearer.cost, realMicroUsd: 700_000, realApproximate: false };
    expect(costPopup(dearer, true).savings).toMatchObject({
      label: 'Cost more than API rates',
      value: '$0.09',
    });
    // Every request on an API key: real = API-equivalent, so there is no saving to show.
    expect(costPopup(replayedSessionSummary(), true).savings).toBeNull();
  });

  it('says so in words for an empty breakdown', () => {
    const popup = costPopup(noUsageSourceSummary(), true);
    expect(popup.breakdowns[0]!.rows).toEqual([]);
    expect(popup.breakdowns[0]!.emptyNote).toBe('No requests yet');
  });
});

describe('the context popup usage rows (SVSB-AREQ3, § Context breakdown)', () => {
  it('shows the occupancy against the window, the cached, written and uncached tokens and the compactions', () => {
    const popup = contextUsagePopup(replayedSessionSummary());
    expect(popup.occupancy).toBe('3% of 1M (33,400 tokens)');
    expect(popup.model).toBe('Opus 5.5');
    expect(popup.modelId).toBe('claude-opus-5-5');
    expect(popup.tokens).toEqual([
      { label: 'Cached', value: '30,000 (90%)' },
      { label: 'Written', value: '2,000 (6%)' },
      { label: 'Uncached', value: '300 (1%)' },
      { label: 'Output', value: '1,100 (3%)' },
    ]);
    expect(popup.compactions).toEqual([{ label: '#1', value: '1% → 3%' }]);
    expect(popup.notes).toEqual([]);
  });

  it('says the model is unknown for the default window, and `?` for a compaction end that does not exist', () => {
    const summary = replayedSessionSummary({ partial: true });
    summary.context = {
      ...summary.context!,
      window: { tokens: 200_000, source: 'default' },
      compactions: [{ requestId: 'req_05', completedAtMs: 0, beforePercent: 91 }],
    };
    const popup = contextUsagePopup(summary);
    expect(popup.occupancy).toBe('3% of 200K (model unknown) (33,400 tokens)');
    expect(popup.compactions).toEqual([{ label: '#1', value: '91% → ?' }]);
    expect(popup.notes).toEqual(['Partial: some requests may be missing']);
  });

  it('says there is no main request yet before the first', () => {
    const { context: _context, ...fresh } = replayedSessionSummary({ requests: 0 });
    const popup = contextUsagePopup(fresh as SessionUsageSummary);
    expect(popup.occupancy).toBeNull();
    expect(popup.tokens).toEqual([]);
    expect(popup.compactions).toEqual([]);
  });
});

describe('the fixture is the Rust fixture', () => {
  it('holds the literals the Rust tests assert', () => {
    const summary = replayedSessionSummary();
    expect(summary.cost.apiEquivalentMicroUsd).toBe(608_200);
    expect(summary.cost.realMicroUsd).toBe(608_200);
    expect(summary.rate.apiEquivalentMicroUsdPerHour).toBe(2_494_800);
    expect(summary.context?.percent).toBe(3);
    expect(summary.context?.tokens).toBe(33_400);
    expect(summary.cost.byKind).toMatchObject({
      uncachedInput: 22_600,
      cacheRead: 12_000,
      cacheWrite5m: 287_500,
      cacheWrite1h: 96_000,
      output: 190_100,
    });
    expect(EXPECTED.totalMicroUsd).toBe(608_200);
    // The by-role split adds up to the total, as the Rust test's does.
    expect(summary.cost.byRole.reduce((sum, row) => sum + row.apiEquivalentMicroUsd, 0)).toBe(
      608_200,
    );
  });
});
