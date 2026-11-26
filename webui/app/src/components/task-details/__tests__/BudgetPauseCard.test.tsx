/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Spend Circuit-Breakers M5 (specs/Spend-Circuit-Breakers.md § "Smart Inbox
 * Escalation & Notification Routing", item 1, and § "Resuming via CLI, REST,
 * and WebUI"): the budget approval card of a `paused_by_budget` session.
 *
 * The real component renders in jsdom. The approval is the card's `approve`
 * prop, a plain function the test supplies as the inbox context supplies it
 * in the app; its refusals are real `ApiClientError`s built from the
 * server's refusal bodies with `ApiClientError.fromResponse`, so the card's
 * reading of them is the production path. The server side of the approval
 * runs for real in crates/ah-rest-server/tests/sdk_budget.rs and in the
 * Playwright test webui/e2e-tests/tests/spend-m5-budget-approval.spec.ts.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import { ApiClientError, type InboxItem } from '@agent-harbor/rest-client';
import { moneyForms } from '../../../test/money-forms';
import { BudgetPauseCard } from '../BudgetPauseCard';

afterEach(cleanup);

const NOW = Date.parse('2026-11-17T10:01:20Z');

function item(): InboxItem {
  return {
    id: 's-1@1',
    kind: 'budget_approval_required',
    priority: 'high',
    session: { id: 's-1', status: 'paused_by_budget' },
    position: 1,
    explanation: 'paused by budget',
    enteredAt: '2026-11-17T10:00:00Z',
    cacheWarmth: { state: 'warm', deadline: '2026-11-17T10:05:00Z', confidence: 'exact' },
    budget: {
      pause: {
        trippedAtMs: 1,
        scope: 'campaign',
        window: 'per_campaign',
        unit: 'usd',
        limitValue: 10_000_000,
        spentValue: 10_040_000,
        suggestedTopUp: 2_540_000,
      },
      campaignId: 'task-1',
      pausedSessions: ['s-1', 's-2'],
      cacheExpiresInSecs: 220,
      spend: {
        tokens: { uncachedInput: 1_010, cacheRead: 5_000, cacheWrite: 500, output: 1_040 },
        costMicrodollars: 10_290_000,
        unpricedTurns: 0,
        topSessions: [
          { id: 's-1', tokens: 2_000, costMicrodollars: 10_040_000 },
          { id: 's-2', tokens: 5_550, costMicrodollars: 250_000 },
        ],
        topModels: [{ id: 'claude-sonnet-4-5', tokens: 7_550, costMicrodollars: 10_290_000 }],
      },
    },
  } as InboxItem;
}

async function refusal(status: number, body: unknown): Promise<ApiClientError> {
  return ApiClientError.fromResponse(
    new Response(JSON.stringify(body), {
      status,
      headers: { 'content-type': 'application/json' },
    }),
  );
}

const approved = {
  overrideId: 'o-1',
  scope: 'campaign',
  window: 'per_campaign',
  unit: 'usd',
  delta: 10_000_000,
  newLimit: 20_000_000,
  spent: 10_040_000,
  approvedBy: 'owner',
  resumed: [
    { sessionId: 's-1', status: 'running' as const, woken: true },
    { sessionId: 's-2', status: 'running' as const, woken: true },
  ],
};

describe('BudgetPauseCard', () => {
  it('shows the banner, the breakdown and the countdown, and money only in the allowed forms', () => {
    render(() => (
      <BudgetPauseCard sessionId="s-1" item={item()} serverNowMs={NOW} approve={vi.fn()} />
    ));
    expect(screen.getByTestId('budget-pause-banner').textContent).toContain(
      'Campaign per-campaign USD budget reached: 100% used',
    );
    expect(screen.getByTestId('budget-pause-siblings').textContent).toContain('2 sessions');
    expect(screen.getByTestId('budget-cache-countdown').textContent).toMatch(
      /^Cache warm for 3m 40s/,
    );
    expect(
      screen.getAllByTestId('budget-breakdown-row').map(row => row.dataset['category']),
    ).toEqual(['uncachedInput', 'cacheRead', 'cacheWrite', 'output']);
    expect(screen.getAllByTestId('budget-top-session').map(row => row.dataset['id'])).toEqual([
      's-1',
      's-2',
    ]);
    // WUI-AREQ1: the spend in the details, the real (subscription-equivalent) cost
    // first, which the budget does not carry and says so, then the API-rate
    // equivalent, labelled and with the cost popup's tooltip.
    const money = screen.getByTestId('budget-spend-money');
    expect(money.dataset['money']).toBe('detail');
    expect([...money.querySelectorAll('dt')].map(dt => [dt.textContent, dt.title])).toEqual([
      ['Real cost', expect.stringMatching(/^Subscription-equivalent: /)],
      ['API-equivalent cost', expect.stringMatching(/^API-rate equivalent: /)],
    ]);
    expect([...money.querySelectorAll('dd')].map(dd => dd.textContent)).toEqual([
      'not known: the budget counts its spend at API rates',
      '$10.04 of the $10.00 ceiling',
    ]);
    // No other money on the card: no unlabelled amount, no API-rate figure outside
    // the details, and the top-ups are the operator's budget amounts.
    expect(moneyForms(screen.getByTestId('budget-pause-card'))).toEqual({
      unlabelled: [],
      apiRateOutsidePopup: [],
      chips: [],
    });
    expect(screen.getByTestId('budget-actions').dataset['money']).toBe('top-up');
    expect(screen.getAllByTestId('budget-approve-quick').map(button => button.textContent)).toEqual(
      ['Approve +$10 & Resume', 'Approve +$50 & Resume'],
    );
  });

  it('approves +$10 in one click and reports the resumed sessions', async () => {
    const approve = vi.fn().mockResolvedValue(approved);
    render(() => (
      <BudgetPauseCard sessionId="s-1" item={item()} serverNowMs={NOW} approve={approve} />
    ));
    fireEvent.click(screen.getAllByTestId('budget-approve-quick')[0]!);
    await waitFor(() =>
      expect(screen.getByTestId('budget-approved').textContent).toBe(
        'Approved +$10 by owner; 2 sessions resumed.',
      ),
    );
    expect(approve).toHaveBeenCalledWith({ unit: 'usd', mode: 'add', amount: 10_000_000 });
  });

  it('tells a solo operator to approve from the CLI when the server refuses this caller', async () => {
    const approve = vi.fn().mockRejectedValue(
      await refusal(403, {
        error: 'spend_approval_forbidden',
        detail: 'approving a budget without signing in needs the local approver credential',
      }),
    );
    render(() => (
      <BudgetPauseCard sessionId="s-1" item={item()} serverNowMs={NOW} approve={approve} />
    ));
    fireEvent.click(screen.getAllByTestId('budget-approve-quick')[1]!);
    await waitFor(() =>
      expect(screen.getByTestId('budget-refusal-title').textContent).toMatch(
        /can't approve this budget from here/,
      ),
    );
    expect(screen.getByTestId('budget-refusal-command').textContent).toBe(
      "ah session resume s-1 --approve-budget '+$50'",
    );
    expect(screen.queryByTestId('budget-approved')).toBeNull();
  });

  it('names the next approver when the envelope is exceeded, and reloads a stale pause', async () => {
    const onStale = vi.fn();
    const approve = vi
      .fn()
      .mockRejectedValueOnce(
        await refusal(403, {
          error: 'spend_envelope_exceeded',
          detail: 'lead approved $25.00 of a $30.00 monthly envelope',
          nextApprover: { role: 'product-owner', people: ['maria'] },
        }),
      )
      .mockRejectedValueOnce(
        await refusal(409, { error: 'spend_pause_already_approved', detail: 'already raised' }),
      );
    render(() => (
      <BudgetPauseCard
        sessionId="s-1"
        item={item()}
        serverNowMs={NOW}
        approve={approve}
        onStale={onStale}
      />
    ));
    fireEvent.click(screen.getAllByTestId('budget-approve-quick')[1]!);
    await waitFor(() =>
      expect(screen.getByTestId('budget-refusal-next').textContent).toBe(
        'Ask product-owner (maria) to approve it.',
      ),
    );
    expect(onStale).not.toHaveBeenCalled();
    fireEvent.click(screen.getAllByTestId('budget-approve-quick')[0]!);
    await waitFor(() =>
      expect(screen.getByTestId('budget-refusal-title').textContent).toMatch(/already approved/),
    );
    expect(onStale).toHaveBeenCalledTimes(1);
  });

  // Round D's test; round D2 changed only the refusal title it matches
  // ("higher budgets" became "other budgets of this session", since a
  // narrower level or another window of the tripped level can need a top-up).
  it('asks an amount per ancestor level the server names and approves with them', async () => {
    const approve = vi
      .fn()
      .mockRejectedValueOnce(
        await refusal(409, {
          error: 'spend_ancestor_top_up_required',
          detail: 'role needs at least +$1.50, org needs at least +$0.05',
          topUpGaps: [
            { level: 'role', unit: 'usd', minimum: 1_500_000 },
            { level: 'org', unit: 'usd', minimum: 40_001 },
          ],
        }),
      )
      .mockResolvedValueOnce({
        ...approved,
        ancestors: [
          {
            overrideId: 'o-2',
            level: 'role',
            scope: 'role:implementer',
            window: 'daily',
            unit: 'usd',
            delta: 2_000_000,
            newLimit: 12_000_000,
            spent: 11_500_000,
          },
          {
            overrideId: 'o-3',
            level: 'org',
            scope: 'org',
            window: 'monthly',
            unit: 'usd',
            delta: 50_000,
            newLimit: 10_050_000,
            spent: 10_040_000,
          },
        ],
      });
    render(() => (
      <BudgetPauseCard sessionId="s-1" item={item()} serverNowMs={NOW} approve={approve} />
    ));
    fireEvent.click(screen.getAllByTestId('budget-approve-quick')[0]!);
    await waitFor(() => expect(screen.getByTestId('budget-ancestor-form')).toBeTruthy());
    expect(screen.getByTestId('budget-refusal-title').textContent).toMatch(
      /other budgets of this session are at their limit too/,
    );
    const fields = screen.getAllByTestId('budget-ancestor-amount') as HTMLInputElement[];
    expect(fields.map(field => [field.dataset['level'], field.value])).toEqual([
      ['role', '+$1.50'],
      ['org', '+$0.05'],
    ]);
    expect(screen.getByTestId('budget-ancestor-form').textContent).toMatch(
      /Role \(at least \+\$1\.50\)/,
    );

    // Below its minimum: refused on the card, nothing sent.
    fireEvent.input(fields[0]!, { target: { value: '+$1' } });
    fireEvent.click(screen.getByTestId('budget-ancestor-submit'));
    expect(screen.getByTestId('budget-ancestor-error').textContent).toBe(
      'Role needs at least +$1.50',
    );
    expect(approve).toHaveBeenCalledTimes(1);

    fireEvent.input(fields[0]!, { target: { value: '+$2' } });
    fireEvent.click(screen.getByTestId('budget-ancestor-submit'));
    await waitFor(() => expect(approve).toHaveBeenCalledTimes(2));
    expect(approve).toHaveBeenLastCalledWith({
      unit: 'usd',
      mode: 'add',
      amount: 10_000_000,
      topUps: [
        { level: 'role', unit: 'usd', amount: 2_000_000 },
        { level: 'org', unit: 'usd', amount: 50_000 },
      ],
    });
    await waitFor(() =>
      expect(screen.getByTestId('budget-approved').textContent).toMatch(
        /^Approved \+\$10 \(and \+\$2 on Role implementer daily, \+\$0\.05 on Organization monthly\)/,
      ),
    );
    expect(screen.queryByTestId('budget-ancestor-form')).toBeNull();
  });

  it('takes a new ceiling for a level and names the session level', async () => {
    const approve = vi
      .fn()
      .mockRejectedValueOnce(
        await refusal(409, {
          error: 'spend_ancestor_top_up_required',
          detail: 'branch needs at least +$0.05',
          topUpGaps: [{ level: 'branch', unit: 'usd', minimum: 40_001 }],
        }),
      )
      .mockResolvedValueOnce(approved);
    render(() => (
      <BudgetPauseCard sessionId="s-1" item={item()} serverNowMs={NOW} approve={approve} />
    ));
    fireEvent.click(screen.getAllByTestId('budget-approve-quick')[0]!);
    await waitFor(() => expect(screen.getByTestId('budget-ancestor-form')).toBeTruthy());
    expect(screen.getByTestId('budget-ancestor-form').textContent).toMatch(
      /This session \(at least \+\$0\.05\)/,
    );
    const [field] = screen.getAllByTestId('budget-ancestor-amount') as HTMLInputElement[];
    fireEvent.input(field!, { target: { value: '$12' } });
    fireEvent.click(screen.getByTestId('budget-ancestor-submit'));
    await waitFor(() => expect(approve).toHaveBeenCalledTimes(2));
    expect(approve).toHaveBeenLastCalledWith({
      unit: 'usd',
      mode: 'add',
      amount: 10_000_000,
      topUps: [{ level: 'branch', unit: 'usd', mode: 'set', amount: 12_000_000 }],
    });
  });

  it('approves a custom top-up with a reason, and refuses bad input locally', async () => {
    const approve = vi.fn().mockResolvedValue(approved);
    render(() => (
      <BudgetPauseCard sessionId="s-1" item={item()} serverNowMs={NOW} approve={approve} />
    ));
    fireEvent.click(screen.getByTestId('budget-custom-toggle'));
    const amount = screen.getByTestId('budget-custom-amount') as HTMLInputElement;
    expect(amount.value).toBe('+$2.54');
    fireEvent.input(amount, { target: { value: '+2M-tokens' } });
    fireEvent.click(screen.getByTestId('budget-custom-submit'));
    expect(screen.getByTestId('budget-custom-error').textContent).toMatch(/in USD/);
    expect(approve).not.toHaveBeenCalled();
    fireEvent.input(amount, { target: { value: '$150' } });
    fireEvent.input(screen.getByTestId('budget-custom-reason'), {
      target: { value: 'Windows VM round' },
    });
    fireEvent.click(screen.getByTestId('budget-custom-submit'));
    await waitFor(() =>
      expect(approve).toHaveBeenCalledWith({
        unit: 'usd',
        mode: 'set',
        amount: 150_000_000,
        reason: 'Windows VM round',
      }),
    );
  });

  it('cancels the session through the app, and the compact card has only the quick top-ups', () => {
    const onCancel = vi.fn();
    render(() => (
      <BudgetPauseCard
        sessionId="s-1"
        item={item()}
        serverNowMs={NOW}
        approve={vi.fn()}
        onCancel={onCancel}
      />
    ));
    fireEvent.click(screen.getByTestId('budget-cancel-session'));
    expect(onCancel).toHaveBeenCalledTimes(1);
    cleanup();
    render(() => (
      <BudgetPauseCard
        compact
        sessionId="s-1"
        item={item()}
        serverNowMs={NOW}
        approve={vi.fn()}
        onCancel={onCancel}
      />
    ));
    expect(screen.getAllByTestId('budget-approve-quick')).toHaveLength(2);
    expect(screen.queryByTestId('budget-cost-breakdown')).toBeNull();
    expect(screen.queryByTestId('budget-spend-money')).toBeNull();
    expect(screen.queryByTestId('budget-custom-toggle')).toBeNull();
    expect(screen.queryByTestId('budget-cancel-session')).toBeNull();
  });

  it("keeps the server's dollars of a too-small USD top-up, labelled as API-equivalent (WUI-AREQ1)", async () => {
    const detail =
      '$10.04 spent leaves a ceiling of $6.00 at or above its 100% hard threshold: approve a larger top-up';
    const approve = vi
      .fn()
      .mockRejectedValue(await refusal(422, { error: 'spend_top_up_invalid', detail }));
    render(() => (
      <BudgetPauseCard sessionId="s-1" item={item()} serverNowMs={NOW} approve={approve} />
    ));
    fireEvent.click(screen.getAllByTestId('budget-approve-quick')[0]!);
    const shown = await screen.findByTestId('budget-refusal-detail');
    expect(shown.textContent).toBe(`API-equivalent dollars: ${detail}`);
    expect(screen.getByTestId('budget-refusal-title').textContent).toMatch(/larger top-up/);
    // The detail is a labelled detail area, so the card still has no unlabelled money.
    expect(moneyForms(screen.getByTestId('budget-pause-card'))).toEqual({
      unlabelled: [],
      apiRateOutsidePopup: [],
      chips: [],
    });
  });
});
