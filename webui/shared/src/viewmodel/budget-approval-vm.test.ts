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
  approvedMessage,
  breakdownRows,
  budgetHeadline,
  budgetItemFor,
  cacheLine,
  parseTopUp,
  quickTopUps,
  refusalMessage,
  spenderRows,
  suggestedTopUpText,
} from './budget-approval-vm.js';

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
    // WUI-AREQ1: no dollar value derived from API prices.
    expect(budgetHeadline(usdPause)).not.toMatch(/\$/);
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

  it('never repeats the spend in dollars when a USD top-up is too small', () => {
    // The server's detail quotes the API-price spend; WUI-AREQ1 keeps it off the card.
    const detail =
      '$10.04 spent leaves a ceiling of $6.00 at or above its 100% hard threshold: approve a larger top-up';
    const usd = refusalMessage({ status: 422, code: 'spend_top_up_invalid', detail }, 's-1', {
      unit: 'usd',
      mode: 'add',
      amount: 1_000_000,
    });
    expect(usd.detail).toBeUndefined();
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
});
