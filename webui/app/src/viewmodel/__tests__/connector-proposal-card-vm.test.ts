/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Connector proposal card view-model (Department SaaS Connectors M6). Pure
 * functions over wire `Proposal` fixtures; `loadProposalQueue` is given a
 * plain function standing in for `apiClient.listConnectorProposals`, because
 * its contract is how it maps an answer or a refusal to a state, and the
 * proposal endpoints are tested over a real server in
 * `crates/ah-rest-server/tests/connector_proposals.rs`.
 */

import { describe, expect, it } from 'vitest';
import {
  executionTone,
  flattenArguments,
  loadProposalQueue,
  MAX_ARGUMENT_ROWS,
  proposalCard,
} from '../connector-proposal-card-vm';
import { EXECUTED_REFUND, PENDING_REFUND } from '~/test/fixtures/department-connectors';

describe('flattenArguments', () => {
  it('lists every leaf with its path and JSON value, marking the amount', () => {
    expect(
      flattenArguments(
        { amount_usd: 150, charge: 'ch_1', lines: [{ qty: 2 }], 'odd key': null, empty: {} },
        'amount_usd',
      ),
    ).toEqual([
      { path: 'amount_usd', value: '150', isAmount: true },
      { path: 'charge', value: '"ch_1"', isAmount: false },
      { path: 'lines[0].qty', value: '2', isAmount: false },
      { path: '["odd key"]', value: 'null', isAmount: false },
      { path: 'empty', value: '{}', isAmount: false },
    ]);
  });

  it('keeps a string and a number of the same digits apart', () => {
    const rows = flattenArguments({ a: '150', b: 150 });
    expect(rows.map(r => r.value)).toEqual(['"150"', '150']);
  });

  it('labels a scalar or empty root', () => {
    expect(flattenArguments(7)).toEqual([{ path: '(arguments)', value: '7', isAmount: false }]);
    expect(flattenArguments([])).toEqual([{ path: '(arguments)', value: '[]', isAmount: false }]);
  });
});

describe('executionTone', () => {
  it('maps each documented state and treats unknown ones as unknown', () => {
    expect(executionTone('not_started')).toBe('idle');
    expect(executionTone('executing')).toBe('running');
    expect(executionTone('executed')).toBe('done');
    expect(executionTone('failed')).toBe('failed');
    expect(executionTone('ambiguous')).toBe('unknown');
    expect(executionTone('something-new')).toBe('unknown');
  });
});

describe('proposalCard', () => {
  it('shows a pending proposal with its route and no decision or receipt', () => {
    const card = proposalCard(PENDING_REFUND);
    expect(card.approvalCategory).toBe('spend.approve');
    expect(card.status).toBe('pending');
    expect(card.amountUsd).toBe(150);
    expect(card.sessionId).toBe(PENDING_REFUND.session_id);
    expect(card.arguments.find(r => r.isAmount)?.path).toBe('amount_usd');
    expect(card.routeLevels.map(l => [l.role, l.notified])).toEqual([
      ['finance_lead', true],
      ['founder_owner', false],
    ]);
    expect(card.decision).toBeUndefined();
    expect(card.execution).toMatchObject({ state: 'not_started', tone: 'idle' });
    expect(card.execution.receipt).toBeUndefined();
  });

  it('shows the decision and the receipt of an executed proposal', () => {
    const card = proposalCard(EXECUTED_REFUND);
    expect(card.decision).toEqual({ by: 'dana', at: '2026-11-15T10:00:00Z', note: 'ok' });
    expect(card.execution.tone).toBe('done');
    expect(card.execution.receipt).toMatchObject({
      outcome: 'effect_performed',
      httpStatus: 200,
      attempts: 1,
    });
    expect(JSON.parse(card.execution.receipt!.response)).toEqual({ id: 're_1' });
  });

  it('marks no amount row when the proposal recorded no amount', () => {
    const { amount_usd: _amount, ...rest } = PENDING_REFUND;
    expect(proposalCard(rest).arguments.some(r => r.isAmount)).toBe(false);
  });

  it('caps the rendered arguments and counts the rest', () => {
    const many = Object.fromEntries(
      Array.from({ length: MAX_ARGUMENT_ROWS + 5 }, (_, i) => [`k${i}`, i]),
    );
    const card = proposalCard({ ...PENDING_REFUND, arguments: many });
    expect(card.arguments).toHaveLength(MAX_ARGUMENT_ROWS);
    expect(card.hiddenArgumentCount).toBe(5);
  });
});

describe('loadProposalQueue', () => {
  it('asks for the filtered status, or no status for all', async () => {
    const seen: unknown[] = [];
    const list = async (query: unknown) => {
      seen.push(query);
      return { proposals: [PENDING_REFUND] };
    };
    const pending = await loadProposalQueue(list, 'pending');
    await loadProposalQueue(list, 'all');
    expect(seen).toEqual([{ status: 'pending' }, {}]);
    expect(pending.kind === 'loaded' && pending.cards.map(c => c.id)).toEqual([PENDING_REFUND.id]);
  });

  it('reports a 404 as unavailable and other failures as errors', async () => {
    const notServed = Object.assign(new Error('Not Found'), { status: 404 });
    expect(
      await loadProposalQueue(async () => {
        throw notServed;
      }, 'pending'),
    ).toEqual({ kind: 'unavailable' });
    expect(
      await loadProposalQueue(async () => {
        throw Object.assign(new Error('forbidden'), { status: 403 });
      }, 'pending'),
    ).toEqual({ kind: 'error', message: 'forbidden' });
  });
});
