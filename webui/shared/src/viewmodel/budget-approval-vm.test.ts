/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Unit tests of the budget approval card's view model (Spend Circuit-Breakers
 * M5, specs/Spend-Circuit-Breakers.md § "Smart Inbox Escalation & Notification
 * Routing" and § "Resuming via CLI, REST, and WebUI"). The inputs are built in
 * the shapes `GET /api/v1/inbox` and the approve-budget routes serve; nothing
 * is stood in for.
 */

import { describe, expect, it } from 'vitest';

import type { BudgetPauseState, InboxBudgetSpend, InboxItem } from '@agent-harbor/rest-client';
import {
  approvalTarget,
  approveCommand,
  approvedMessage,
  breakdownRows,
  budgetHeadline,
  budgetItemFor,
  budgetSpendRows,
  cacheLine,
  parseTopUp,
  quickTopUps,
  refusalMessage,
  spenderRows,
  suggestedTopUpText,
  topUpText,
  withAncestorTopUps,
} from './budget-approval-vm.js';
import { API_EQUIVALENT_TOOLTIP, REAL_COST_TOOLTIP } from './cost-figures.js';

const usdPause: BudgetPauseState = {
  trippedAtMs: 1_800_000_000_000,
  scope: 'campaign',
  window: 'per_campaign',
  unit: 'usd',
  limitValue: 10_000_000,
  spentValue: 10_040_000,
  suggestedTopUp: 2_540_000,
};

const tokenPause: BudgetPauseState = {
  ...usdPause,
  scope: 'role:implementer',
  window: 'daily',
  unit: 'tokens',
  limitValue: 2_000_000,
  spentValue: 2_100_000,
  suggestedTopUp: 600_000,
};

function item(overrides: Partial<InboxItem> = {}): InboxItem {
  return {
    id: 's-1@1',
    kind: 'budget_approval_required',
    priority: 'high',
    session: { id: 's-1', status: 'paused_by_budget' },
    position: 1,
    explanation: 'paused by budget',
    enteredAt: '2026-11-17T10:00:00Z',
    budget: { pause: usdPause, campaignId: 'task-1', pausedSessions: ['s-1', 's-2'] },
    ...overrides,
  } as InboxItem;
}

describe('budget approval view model', () => {
  it('names the tripped scope and window without a cost', () => {
    expect(budgetHeadline(usdPause)).toBe('Campaign per-campaign USD budget reached: 100% used');
    expect(budgetHeadline(tokenPause)).toBe(
      'Role implementer daily token budget reached: 2.1M of 2M tokens used',
    );
    // WUI-AREQ1: the headline is a share of the ceiling; money is in the details.
    expect(budgetHeadline(usdPause)).not.toMatch(/\$/);
  });

  it('gives the spend in the allowed money forms: the real cost, then the API-equivalent labelled (WUI-AREQ1)', () => {
    // The budget counts its spend at API rates only: the real figure says it is not
    // known instead of guessing, and the API-rate figure carries its label and tooltip.
    expect(budgetSpendRows(usdPause, undefined)).toEqual([
      {
        key: 'real',
        label: 'Real cost',
        value: 'not known: the budget counts its spend at API rates',
        title: REAL_COST_TOOLTIP,
      },
      {
        key: 'api-equivalent',
        label: 'API-equivalent cost',
        value: '$10.04 of the $10.00 ceiling',
        title: API_EQUIVALENT_TOOLTIP,
      },
    ]);
    const spend: InboxBudgetSpend = {
      tokens: { uncachedInput: 1, cacheRead: 1, cacheWrite: 1, output: 1 },
      costMicrodollars: 4_500_000,
      unpricedTurns: 2,
      topSessions: [],
      topModels: [],
    };
    // A token ceiling: the priced turns' API-equivalent cost, when the item carries the spend.
    expect(budgetSpendRows(tokenPause, spend).map(row => [row.label, row.value])).toEqual([
      ['Real cost', 'not known: the budget counts its spend at API rates'],
      ['API-equivalent cost', '$4.50 (2 turns not priced)'],
    ]);
    expect(budgetSpendRows(tokenPause, undefined)).toEqual([]);
    // No dollar figure is unlabelled: every row names its figure.
    for (const row of budgetSpendRows(usdPause, spend)) {
      expect(row.label).toMatch(/^(Real cost|API-equivalent cost)$/);
    }
  });

  it('offers +$10 and +$50 on a USD ceiling and the suggestion on a token ceiling', () => {
    expect(quickTopUps(usdPause).map(quick => [quick.label, quick.request])).toEqual([
      ['Approve +$10 & Resume', { unit: 'usd', mode: 'add', amount: 10_000_000 }],
      ['Approve +$50 & Resume', { unit: 'usd', mode: 'add', amount: 50_000_000 }],
    ]);
    expect(quickTopUps(tokenPause).map(quick => quick.label)).toEqual([
      'Approve +600k tokens & Resume',
    ]);
    expect(quickTopUps({ ...usdPause, unit: 'subscription_window_percent' })).toEqual([]);
    expect(suggestedTopUpText(usdPause)).toBe('+$2.54');
    expect(suggestedTopUpText(tokenPause)).toBe('+600000t');
  });

  it('reads the CLI grammar exactly, in the ceiling unit only', () => {
    expect(parseTopUp('+$12.50', 'usd', ' one more round ')).toEqual({
      ok: true,
      request: { unit: 'usd', mode: 'add', amount: 12_500_000, reason: 'one more round' },
    });
    expect(parseTopUp('$150', 'usd')).toEqual({
      ok: true,
      request: { unit: 'usd', mode: 'set', amount: 150_000_000 },
    });
    expect(parseTopUp('+50USD', 'usd')).toMatchObject({
      ok: true,
      request: { amount: 50_000_000 },
    });
    expect(parseTopUp('+1.5M-tokens', 'tokens')).toMatchObject({
      ok: true,
      request: { unit: 'tokens', amount: 1_500_000 },
    });
    expect(parseTopUp('+500k-tokens', 'tokens')).toMatchObject({ request: { amount: 500_000 } });
    expect(parseTopUp('+20000t', 'tokens')).toMatchObject({ request: { amount: 20_000 } });
    for (const bad of ['', '+$0', '+$1.0000001', '2M-tokens', '+1.5t', 'fifty', '+$1.2.3']) {
      expect(parseTopUp(bad, 'usd').ok, bad).toBe(false);
    }
    expect(parseTopUp('+$10', 'tokens')).toEqual({
      ok: false,
      error: 'The tripped ceiling is in tokens: enter a token top-up',
    });
  });

  it('breaks the window down by category and by share of the tripped unit', () => {
    const spend: InboxBudgetSpend = {
      tokens: { uncachedInput: 1_010, cacheRead: 5_000, cacheWrite: 500, output: 1_040 },
      costMicrodollars: 10_290_000,
      unpricedTurns: 0,
      topSessions: [
        { id: 's-1', tokens: 2_000, costMicrodollars: 10_040_000 },
        { id: 's-2', tokens: 5_550, costMicrodollars: 250_000 },
      ],
      topModels: [],
    };
    expect(breakdownRows(spend).map(row => [row.label, row.tokens, row.percent])).toEqual([
      ['Uncached input', '1k', 13],
      ['Cache read', '5k', 66],
      ['Cache write', '500', 7],
      ['Output', '1k', 14],
    ]);
    expect(spenderRows(spend.topSessions, spend, 'usd').map(row => row.share)).toEqual([
      '98%',
      '2%',
    ]);
    expect(spenderRows(spend.topSessions, spend, 'tokens').map(row => row.share)).toEqual([
      '26%',
      '74%',
    ]);
  });

  it('counts the cache down to the server now, and says nothing once it is cold', () => {
    const warm = item({
      cacheWarmth: {
        state: 'warm',
        deadline: '2026-11-17T10:05:00Z',
        confidence: 'exact',
      } as InboxItem['cacheWarmth'],
      budget: { ...item().budget!, cacheExpiresInSecs: 220 },
    });
    const now = Date.parse('2026-11-17T10:01:20Z');
    expect(cacheLine(warm, now)).toMatch(/^Cache warm for 3m 40s/);
    expect(cacheLine(warm, now)).not.toMatch(/\$/);
    expect(cacheLine(warm, Date.parse('2026-11-17T10:05:01Z'))).toBeNull();
    expect(cacheLine(item(), now)).toBeNull();
  });

  it('says what each refusal means and what to do', () => {
    const request = { unit: 'usd' as const, mode: 'add' as const, amount: 10_000_000 };
    const solo = refusalMessage(
      { status: 403, code: 'spend_approval_forbidden', detail: 'needs the credential' },
      's-1',
      request,
    );
    expect(solo.title).toMatch(/can't approve this budget from here/);
    expect(solo.command).toBe("ah session resume s-1 --approve-budget '+$10'");
    const org = refusalMessage(
      {
        status: 403,
        code: 'spend_envelope_exceeded',
        nextApprover: { role: 'product-owner', people: ['maria'] },
      },
      's-1',
      request,
    );
    expect(org.askNext).toBe('product-owner (maria)');
    expect(org.command).toBeUndefined();
    expect(
      refusalMessage({ status: 409, code: 'spend_pause_already_approved' }, 's-1', request).refresh,
    ).toBe(true);
    expect(
      refusalMessage({ status: 409, code: 'not_paused_by_budget' }, 's-1', request).refresh,
    ).toBe(true);
    expect(refusalMessage({ status: 0 }, 's-1', request).title).toMatch(/could not reach/);
  });

  it("keeps the server's dollars of a too-small USD top-up, labelled as API-equivalent", () => {
    // The server's detail quotes the window's spend at API rates; WUI-AREQ1 shows it
    // labelled as such, never as a bare dollar figure.
    const detail =
      '$10.04 spent leaves a ceiling of $6.00 at or above its 100% hard threshold: approve a larger top-up';
    const usd = refusalMessage({ status: 422, code: 'spend_top_up_invalid', detail }, 's-1', {
      unit: 'usd',
      mode: 'add',
      amount: 1_000_000,
    });
    expect(usd.detail).toBe(`API-equivalent dollars: ${detail}`);
    expect(usd.title).not.toMatch(/\$/);
    expect(usd.title).toMatch(/larger top-up/);
    const tokens = refusalMessage(
      { status: 422, code: 'spend_top_up_invalid', detail: '1.2M tokens spent leaves …' },
      's-1',
      { unit: 'tokens', mode: 'add', amount: 1_000 },
    );
    expect(tokens.detail).toBe('1.2M tokens spent leaves …');
  });

  it('finds the item of a sibling and approves a multi-session campaign on the task', () => {
    const items = [item()];
    expect(budgetItemFor(items, 's-2')?.id).toBe('s-1@1');
    expect(budgetItemFor(items, 's-3')).toBeUndefined();
    expect(approvalTarget(items[0], 's-2')).toEqual({ kind: 'task', taskId: 'task-1' });
    const single = item({ budget: { pause: usdPause, pausedSessions: ['s-1'] } });
    expect(approvalTarget(single, 's-1')).toEqual({ kind: 'session', sessionId: 's-1' });
    expect(
      approvedMessage({
        overrideId: 'o',
        scope: 'campaign',
        window: 'per_campaign',
        unit: 'usd',
        delta: 10_000_000,
        newLimit: 20_000_000,
        spent: 10_040_000,
        approvedBy: 'owner',
        resumed: [
          { sessionId: 's-1', status: 'running', woken: true },
          { sessionId: 's-2', status: 'running', woken: false },
        ],
      }),
    ).toBe('Approved +$10 by owner; 2 sessions resumed.');
  });

  // Round D's test, updated for round D2: the refusal's title no longer says
  // "higher budgets" (a narrower level or another window of the tripped level
  // can need a top-up too), and an absolute amount (`$30`), which round D
  // refused on the card, is now sent as a new ceiling; see the round D2 test
  // below. Every other assertion is round D's.
  it('asks a top-up of each ancestor level the server names, at least its minimum', () => {
    const request = { unit: 'usd' as const, mode: 'add' as const, amount: 5_000_000 };
    const message = refusalMessage(
      {
        status: 409,
        code: 'spend_ancestor_top_up_required',
        detail: 'campaign needs at least +$2.05, org needs at least +40001t',
        topUpGaps: [
          { level: 'campaign', unit: 'usd', minimum: 2_040_001 },
          { level: 'org', unit: 'tokens', minimum: 40_001 },
        ],
      },
      's-1',
      request,
    );
    expect(message.refresh).toBe(false);
    expect(message.title).toMatch(/other budgets of this session are at their limit too/);
    const fields = message.ancestors ?? [];
    expect(fields.map(field => [field.label, field.minimumText])).toEqual([
      ['Campaign', '+$2.05'],
      ['Organization', '+40001t'],
    ]);
    // The minimum rounds up to the cent, so the suggested text still clears it.
    expect(topUpText('usd', 2_040_001)).toBe('+$2.05');
    expect(topUpText('usd', 12_000_000)).toBe('+$12');

    // The per-level submission: the refused request, with one explicit
    // top-up per level in its unit.
    const approved = withAncestorTopUps(request, fields, {
      'campaign:usd': '+$2.05',
      'org:tokens': '+50k-tokens',
    });
    expect(approved).toEqual({
      ok: true,
      request: {
        ...request,
        topUps: [
          { level: 'campaign', unit: 'usd', amount: 2_050_000 },
          { level: 'org', unit: 'tokens', amount: 50_000 },
        ],
      },
    });
    if (approved.ok) {
      expect(approveCommand('s-1', approved.request)).toBe(
        "ah session resume s-1 --approve-budget '+$5' --top-up 'campaign=+$2.05' --top-up 'org=+50000t'",
      );
    }
    // Below a minimum, in another unit, or missing: refused here.
    expect(
      withAncestorTopUps(request, fields, { 'campaign:usd': '+$2.04', 'org:tokens': '+50000t' }),
    ).toEqual({ ok: false, error: 'Campaign needs at least +$2.05' });
    const wrongUnit = withAncestorTopUps(request, fields, {
      'campaign:usd': '+$3',
      'org:tokens': '+$1',
    });
    expect(wrongUnit.ok).toBe(false);
    expect(wrongUnit.ok ? '' : wrongUnit.error).toMatch(/^Organization: The organization ceiling/);
    expect(withAncestorTopUps(request, fields, { 'campaign:usd': '+$3' }).ok).toBe(false);
  });

  it('takes the Custom Top-Up grammar per level, a new ceiling and the session level included', () => {
    const request = { unit: 'usd' as const, mode: 'add' as const, amount: 5_000_000 };
    const message = refusalMessage(
      {
        status: 409,
        code: 'spend_ancestor_top_up_required',
        detail: 'branch needs at least +$0.05, org needs at least +$2.05',
        topUpGaps: [
          { level: 'branch', unit: 'usd', minimum: 40_001 },
          { level: 'org', unit: 'usd', minimum: 2_040_001 },
        ],
      },
      's-1',
      request,
    );
    const fields = message.ancestors ?? [];
    expect(fields.map(field => [field.label, field.minimumText])).toEqual([
      ['This session', '+$0.05'],
      ['Organization', '+$2.05'],
    ]);
    // A new ceiling is sent as one: the card cannot know the level's ceiling
    // in force or its spend, so the server checks it. An addition is still
    // held to the minimum here.
    const approved = withAncestorTopUps(request, fields, {
      'branch:usd': '+$0.05',
      'org:usd': '$30',
    });
    expect(approved).toEqual({
      ok: true,
      request: {
        ...request,
        topUps: [
          { level: 'branch', unit: 'usd', amount: 50_000 },
          { level: 'org', unit: 'usd', mode: 'set', amount: 30_000_000 },
        ],
      },
    });
    if (approved.ok) {
      expect(approveCommand('s-1', approved.request)).toBe(
        "ah session resume s-1 --approve-budget '+$5' --top-up 'branch=+$0.05' --top-up 'org=$30'",
      );
    }
    expect(
      withAncestorTopUps(request, fields, { 'branch:usd': '+$0.04', 'org:usd': '$30' }),
    ).toEqual({ ok: false, error: 'This session needs at least +$0.05' });
    const branchTokens = withAncestorTopUps(request, fields, {
      'branch:usd': '+50000t',
      'org:usd': '$30',
    });
    expect(branchTokens.ok ? '' : branchTokens.error).toMatch(
      /^This session: The session's ceiling is in USD/,
    );
    // The grammar has no absolute token ceiling, on the card as in the CLI.
    const tokens = withAncestorTopUps(
      request,
      [{ level: 'org', unit: 'tokens', label: 'Organization', minimum: 1, minimumText: '+1t' }],
      { 'org:tokens': '50000t' },
    );
    expect(tokens.ok).toBe(false);
  });

  it('explains a top-up of a level that needs none, and an approval that raised ancestors', () => {
    const message = refusalMessage(
      {
        status: 422,
        code: 'spend_top_up_not_required',
        detail: 'the session has no usd ceiling at the department level',
      },
      's-1',
      { unit: 'usd', mode: 'add', amount: 1 },
    );
    expect(message.title).toMatch(/does not need it/);
    expect(message.ancestors).toBeUndefined();
    expect(
      approvedMessage({
        overrideId: 'o',
        scope: 'branch',
        window: 'per_branch',
        unit: 'usd',
        delta: 5_000_000,
        newLimit: 15_000_000,
        spent: 10_040_000,
        approvedBy: 'owner',
        resumed: [{ sessionId: 's-1', status: 'running', woken: true }],
        ancestors: [
          {
            overrideId: 'o2',
            level: 'campaign',
            scope: 'campaign',
            window: 'per_campaign',
            unit: 'usd',
            delta: 2_050_000,
            newLimit: 10_050_000,
            spent: 10_040_000,
          },
        ],
      }),
    ).toBe('Approved +$5 (and +$2.05 on Campaign per-campaign) by owner; 1 session resumed.');
  });
});
