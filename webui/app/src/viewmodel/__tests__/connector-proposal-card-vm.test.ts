/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Connector proposal card view-model (Department SaaS Connectors M6). Pure
 * functions over wire `Proposal` fixtures; `loadProposalQueue` and
 * `decideProposal` are given plain functions standing in for
 * `apiClient.listConnectorProposals` and the decision calls, because
 * its contract is how it maps an answer or a refusal to a state, and the
 * proposal endpoints are tested over a real server in
 * `crates/ah-rest-server/tests/connector_proposals.rs`.
 */

import { describe, expect, it, vi } from 'vitest';
import {
  approveConfirmation,
  credentialLabel,
  decideProposal,
  executionTone,
  feedbackError,
  flattenArguments,
  loadProposalQueue,
  MAX_ARGUMENT_ROWS,
  proposalCard,
  refusalMessage,
  spendEnvelope,
} from '../connector-proposal-card-vm';
import {
  APPROVED_BY_WEBUI,
  APPROVED_IN_BROWSER,
  EXECUTED_REFUND,
  PENDING_REFUND,
  REJECTED_BY_WEBUI,
} from '~/test/fixtures/department-connectors';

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

describe('spendEnvelope', () => {
  it("states whether each route level's per-request role envelope covers the amount", () => {
    const proposal = {
      ...PENDING_REFUND,
      routing: {
        ...PENDING_REFUND.routing,
        levels: [
          { role: 'finance_lead', people: ['dana'], covering: [], role_covers: false },
          { role: 'founder_owner', people: [], covering: [], role_covers: true },
          // A level from a store that predates `role_covers`: not covering.
          { role: 'cfo', people: ['kim'], covering: ['kim'] },
        ],
      },
    };
    expect(spendEnvelope(proposal)).toEqual({
      kind: 'per-request',
      amountUsd: 150,
      levels: [
        {
          role: 'finance_lead',
          covers: false,
          label: "finance_lead's per-request envelope does not cover $150.00",
        },
        {
          role: 'founder_owner',
          covers: true,
          label: "founder_owner's per-request envelope covers $150.00",
        },
        { role: 'cfo', covers: false, label: "cfo's per-request envelope does not cover $150.00" },
      ],
    });
    expect(proposalCard(proposal).routeLevels.map(l => l.roleCovers)).toEqual([false, true, false]);
    expect(proposalCard(proposal).spendEnvelope).toEqual(spendEnvelope(proposal));
  });

  it('applies no envelope without an amount or in a workspace without an org', () => {
    const { amount_usd: _amount, ...noAmount } = PENDING_REFUND;
    expect(spendEnvelope(noAmount)).toEqual({
      kind: 'not-applicable',
      reason: 'No amount: no spend envelope applies to this call',
    });
    const solo = {
      ...PENDING_REFUND,
      routing: { ...PENDING_REFUND.routing, levels: [], outcome: 'unrestricted' },
    };
    const summary = spendEnvelope(solo);
    expect(summary.kind).toBe('not-applicable');
    expect(summary.kind === 'not-applicable' && summary.reason).toContain(
      'No spend envelopes are configured',
    );
  });

  it('gives the grant-holders level no role envelope', () => {
    const proposal = {
      ...PENDING_REFUND,
      routing: {
        ...PENDING_REFUND.routing,
        levels: [
          { role: '(grant holders)', people: ['dana'], covering: ['dana'], role_covers: false },
        ],
      },
    };
    expect(spendEnvelope(proposal)).toEqual({ kind: 'per-request', amountUsd: 150, levels: [] });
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

describe('deciding a proposal (operator decision Q)', () => {
  const refusal = (status: number, detail: string) =>
    Object.assign(new Error(`Forbidden: ${detail}`), {
      status,
      apiError: { type: 'about:blank', title: 'x', status, detail },
    });

  it('offers the actions on a pending card only', () => {
    expect(proposalCard(PENDING_REFUND).decidable).toBe(true);
    expect(proposalCard(EXECUTED_REFUND).decidable).toBe(false);
    expect(proposalCard(REJECTED_BY_WEBUI).decidable).toBe(false);
  });

  it('names the proof the local owner decided with', () => {
    expect(proposalCard(REJECTED_BY_WEBUI).decision).toEqual({
      by: 'owner',
      at: '2026-11-18T09:00:00Z',
      note: 'Refund the original card instead',
      credential: 'the desktop app',
    });
    expect(proposalCard(APPROVED_IN_BROWSER).decision?.credential).toBe('the WebUI');
    expect(credentialLabel('approver_token')).toContain('approver credential');
    expect(credentialLabel('gui_token')).toBe('the desktop app');
    expect(credentialLabel('webui_session')).toBe('the WebUI');
    expect(credentialLabel('something_new')).toBe('something_new');
    expect(credentialLabel(undefined)).toBeUndefined();
  });

  it('needs non-blank feedback to reject, and sends nothing without it', async () => {
    expect(feedbackError('')).toBeDefined();
    expect(feedbackError('  \n ')).toBeDefined();
    expect(feedbackError('wrong charge')).toBeUndefined();
    const services = { approve: vi.fn(), reject: vi.fn() };
    const outcome = await decideProposal(services, PENDING_REFUND.id, {
      verdict: 'reject',
      feedback: '   ',
    });
    expect(outcome).toMatchObject({ kind: 'refused', reload: false });
    expect(services.reject).not.toHaveBeenCalled();
  });

  it('rejects with the trimmed feedback and rebuilds the card from the answer', async () => {
    const services = {
      approve: vi.fn(),
      reject: vi.fn(async () => REJECTED_BY_WEBUI),
    };
    const outcome = await decideProposal(services, PENDING_REFUND.id, {
      verdict: 'reject',
      feedback: '  Refund the original card instead ',
    });
    expect(services.reject).toHaveBeenCalledWith(
      PENDING_REFUND.id,
      'Refund the original card instead',
    );
    expect(services.approve).not.toHaveBeenCalled();
    expect(outcome.kind).toBe('decided');
    if (outcome.kind !== 'decided') return;
    expect(outcome.card.status).toBe('rejected');
    expect(outcome.card.decidable).toBe(false);
  });

  it('approves with an optional note and shows the receipt it answers', async () => {
    const services = {
      approve: vi.fn(async () => APPROVED_BY_WEBUI),
      reject: vi.fn(),
    };
    const plain = await decideProposal(services, PENDING_REFUND.id, { verdict: 'approve' });
    await decideProposal(services, PENDING_REFUND.id, { verdict: 'approve', note: ' ok ' });
    await decideProposal(services, PENDING_REFUND.id, { verdict: 'approve', note: '  ' });
    expect(services.approve.mock.calls).toEqual([
      [PENDING_REFUND.id, {}],
      [PENDING_REFUND.id, { note: 'ok' }],
      [PENDING_REFUND.id, {}],
    ]);
    expect(services.reject).not.toHaveBeenCalled();
    expect(plain.kind).toBe('decided');
    if (plain.kind !== 'decided') return;
    expect(plain.card.execution.tone).toBe('done');
    expect(plain.card.execution.receipt?.outcome).toBe('effect_performed');
  });

  it("reports a refusal with the server's reason, reloading after a conflict", async () => {
    const answer = async (status: number, detail: string) =>
      decideProposal(
        {
          approve: async () => {
            throw refusal(status, detail);
          },
          reject: vi.fn(),
        },
        PENDING_REFUND.id,
        { verdict: 'approve' },
      );
    const forbidden = await answer(
      403,
      'the WebUI session cookie (`ah_ui_session`) decides a proposal only when the session is live',
    );
    expect(forbidden).toMatchObject({ kind: 'refused', status: 403, reload: false });
    if (forbidden.kind === 'refused') {
      expect(forbidden.message).toContain('Not allowed');
      expect(forbidden.message).toContain('only when the session is live');
    }
    expect(await answer(409, 'already approved')).toMatchObject({ status: 409, reload: true });
    const unregistered = await answer(422, 'no action');
    expect(unregistered).toMatchObject({ status: 422, reload: false });
    if (unregistered.kind === 'refused') {
      expect(unregistered.message).toContain('no integration action');
    }
    const offline = await decideProposal(
      {
        approve: async () => {
          throw new Error('Network down');
        },
        reject: vi.fn(),
      },
      PENDING_REFUND.id,
      { verdict: 'approve' },
    );
    expect(offline).toMatchObject({ kind: 'refused', reload: false });
    if (offline.kind === 'refused')
      expect(offline.message).toBe('The decision failed: Network down');
    expect(refusalMessage(400, undefined)).toBe('The server refused the request');
  });

  it('asks to confirm an approval with the tool and the amount', () => {
    const card = proposalCard(PENDING_REFUND);
    expect(approveConfirmation(card)).toBe(
      'Approve and run stripe.refunds.create for $150.00 now? It runs once, exactly as shown.',
    );
    const { amount_usd: _amount, ...rest } = PENDING_REFUND;
    expect(approveConfirmation(proposalCard(rest))).toBe(
      'Approve and run stripe.refunds.create now? It runs once, exactly as shown.',
    );
  });
});
