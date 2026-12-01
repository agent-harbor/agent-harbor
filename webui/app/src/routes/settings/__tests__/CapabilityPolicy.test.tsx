/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Capability policy (specs/Interactive-Login-Requests.md APR-AREQ7
 * to APR-AREQ11; milestone AQ11's "Capability policy settings page").
 *
 * The page picks a preset, edits an entry, lists every capability whose effect
 * would change before the save, says when saving asks for the APR-AREQ6
 * confirmation (a spend capability becoming unattended), offers to settle the
 * pending requests a loosening would settle, and shows the audit trail. A
 * request card shows "Settled by policy" with the revision and key, its
 * countdown, and a Cancel action in the cancel window.
 *
 * The REST calls are mocked at the module boundary; every effect shown is
 * what the mocked server answers.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import type {
  ApprovalRequest,
  CapabilityPolicy,
  CapabilitySummary,
  PolicyPreview,
} from '@agent-harbor/rest-client';

const getCapabilityPolicy = vi.hoisted(() => vi.fn());
const listCapabilities = vi.hoisted(() => vi.fn());
const listPolicyPresets = vi.hoisted(() => vi.fn());
const previewCapabilityPolicy = vi.hoisted(() => vi.fn());
const patchCapabilityPolicy = vi.hoisted(() => vi.fn());
const listPendingSettlements = vi.hoisted(() => vi.fn());
const settlePendingRequests = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', async () => {
  const actual = await vi.importActual<typeof import('@agent-harbor/rest-client')>(
    '@agent-harbor/rest-client',
  );
  return {
    buildDisabledCard: actual.buildDisabledCard,
    apiClient: {
      getCapabilityPolicy,
      listCapabilities,
      listPolicyPresets,
      previewCapabilityPolicy,
      patchCapabilityPolicy,
      listPendingSettlements,
      settlePendingRequests,
      getUserPreferences: vi.fn(async () => ({})),
      updateUserPreferences: vi.fn(async () => ({})),
      getVoiceTtsBackends: vi.fn(async () => ({ engines: [] })),
      listExtensions: vi.fn(async () => ({ items: [] })),
      getExtensionDefaults: vi.fn(async () => ({ scope: 'org', enabled: [], effective: [] })),
    },
  };
});

import Settings from '../../(app)/settings';
import { ApprovalRequestCard } from '@agent-harbor/webui-shared/components/task-details/cards/ApprovalRequestCard';
import { ApprovalRequestVM } from '@agent-harbor/webui-shared/viewmodel/approval-request-vm';

function policy(revision: number, effects: CapabilityPolicy['effects']): CapabilityPolicy {
  return {
    scope: 'workspace',
    inherited: false,
    revision,
    ceiling: [],
    defaults: [{ capability: 'solve_captcha' }],
    profiles: {},
    templates: {},
    preset: 'standard',
    effects,
    cap: {},
    audit: [
      {
        at: '2026-11-24T10:00:00.000Z',
        event: 'policy_changed',
        actor: 'admin@example.test',
        actorKind: 'person',
        policyChange: {
          credential: 'ui-token',
          revisionBefore: revision - 1,
          revisionAfter: revision,
          entries: [],
          fields: [],
          effective: [
            {
              capability: 'message_new',
              context: 'session',
              before: 'approval',
              after: 'unattended',
            },
          ],
        },
      },
    ],
  };
}

const ORG: CapabilityPolicy = { ...policy(0, {}), scope: 'org', audit: [] };

function summary(
  name: string,
  className: CapabilitySummary['class'],
  effect: 'unattended' | 'approval' | 'denied',
): CapabilitySummary {
  return {
    name,
    family: 'step',
    class: className,
    bundle: 'spend.approve',
    defaultCancelWindowSeconds: 600,
    limitFields: [],
    hasTriggerOperation: false,
    effects: [
      {
        capability: name,
        class: className,
        session:
          effect === 'unattended'
            ? { effect, source: { kind: 'entry', key: name } }
            : { effect, source: { kind: 'default' } },
      },
    ],
  };
}

const PREVIEW: PolicyPreview = {
  change: {
    credential: 'preview',
    revisionBefore: 3,
    revisionAfter: 4,
    entries: [{ key: 'pay', after: { effect: 'unattended' } }],
    fields: [],
    effective: [
      { capability: 'pay', context: 'session', before: 'approval', after: 'unattended' },
      { capability: 'accept_offer', context: 'session', before: 'approval', after: 'unattended' },
    ],
  },
  confirmation: 'os',
  uncapped: [],
};

function renderPage() {
  return render(() => (
    <MetaProvider>
      <Settings initialTab="capability-policy" />
    </MetaProvider>
  ));
}

describe('Capability policy settings page', () => {
  beforeEach(() => {
    getCapabilityPolicy.mockResolvedValue([
      ORG,
      policy(3, { message_new: { effect: 'unattended' } }),
    ]);
    listCapabilities.mockResolvedValue([
      summary('message_new', 'outward', 'unattended'),
      summary('pay', 'spend', 'approval'),
      summary('solve_captcha', 'outward', 'approval'),
    ]);
    listPolicyPresets.mockResolvedValue([
      { name: 'approve-all', description: 'Every step waits', effects: {} },
      { name: 'standard', description: 'Today', effects: {} },
      { name: 'unattended-all', description: 'Everything', effects: {} },
    ]);
    previewCapabilityPolicy.mockResolvedValue(PREVIEW);
    patchCapabilityPolicy.mockResolvedValue(policy(4, {}));
    listPendingSettlements.mockResolvedValue({
      revision: 4,
      items: [
        { requestId: '7', summary: 'Pay the deposit', capabilities: ['pay'], approvable: true },
        {
          requestId: '8',
          summary: 'Accept the offer',
          capabilities: ['accept_offer'],
          approvable: false,
          whyNot: 'approving it needs the spend.approve grant',
        },
      ],
    });
    settlePendingRequests.mockResolvedValue({ revision: 4, items: [], settled: ['7'] });
  });
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('shows each effect with its source and the workspace defaults, and the audit trail', async () => {
    renderPage();
    const rows = await screen.findAllByTestId('capability-policy-row');
    expect(rows).toHaveLength(3);
    const message = rows.find(row => row.dataset['capability'] === 'message_new');
    expect(message?.textContent).toContain('unattended');
    expect(message?.textContent).toContain('entry message_new');
    const captcha = rows.find(row => row.dataset['capability'] === 'solve_captcha');
    expect(captcha?.textContent).toContain('granted to every session');
    expect(screen.getByTestId('capability-policy-revision').textContent).toContain('Revision 3');
    const audit = screen.getAllByTestId('capability-policy-audit-entry');
    expect(audit[0]?.textContent).toContain('revision 2 → 3');
    expect(audit[0]?.textContent).toContain('message_new (session): approval → unattended');
    expect(listCapabilities).toHaveBeenCalledWith('default');
  });

  it('picks a preset, edits an entry, reviews every change, asks for the confirmation, saves and offers the pending settlements', async () => {
    renderPage();
    await screen.findAllByTestId('capability-policy-row');
    fireEvent.change(screen.getByTestId('capability-policy-preset'), {
      target: { value: 'unattended-all' },
    });
    fireEvent.input(screen.getByTestId('capability-policy-entry-key'), {
      target: { value: 'pay' },
    });
    fireEvent.change(screen.getByTestId('capability-policy-entry-effect'), {
      target: { value: 'unattended' },
    });
    fireEvent.input(screen.getByTestId('capability-policy-entry-per-step'), {
      target: { value: '10000' },
    });
    fireEvent.input(screen.getByTestId('capability-policy-entry-period'), {
      target: { value: '50000' },
    });
    fireEvent.input(screen.getByTestId('capability-policy-entry-currency'), {
      target: { value: 'eur' },
    });
    fireEvent.click(screen.getByTestId('capability-policy-entry-apply'));
    fireEvent.click(screen.getByTestId('capability-policy-review'));

    await screen.findByTestId('capability-policy-review-panel');
    const expectedPatch = {
      preset: 'unattended-all',
      effects: {
        pay: {
          effect: 'unattended',
          limits: {
            maxPerStepMinor: 10000,
            periodCap: { maxMinor: 50000, windowSeconds: 86400 },
            currency: 'EUR',
          },
        },
      },
    };
    expect(previewCapabilityPolicy).toHaveBeenCalledWith('workspace', expectedPatch, {
      revision: 3,
    });
    const changes = screen.getAllByTestId('capability-policy-change').map(item => item.textContent);
    expect(changes).toEqual([
      'pay (session): approval → unattended',
      'accept_offer (session): approval → unattended',
    ]);
    expect(screen.getByTestId('capability-policy-confirmation').textContent).toContain(
      'confirm it is you',
    );
    expect(patchCapabilityPolicy).not.toHaveBeenCalled();

    fireEvent.click(screen.getByTestId('capability-policy-save'));
    await waitFor(() =>
      expect(patchCapabilityPolicy).toHaveBeenCalledWith('workspace', expectedPatch, {
        revision: 3,
      }),
    );
    const pending = await screen.findByTestId('capability-policy-pending');
    expect(pending.textContent).toContain('2 pending requests');
    expect(pending.textContent).toContain(
      'stays pending: approving it needs the spend.approve grant',
    );
    // Only the approvable one is selected, and only what is selected is sent.
    const boxes = screen.getAllByTestId('capability-policy-pending-select') as HTMLInputElement[];
    expect(boxes.map(box => [box.dataset['requestId'], box.checked, box.disabled])).toEqual([
      ['7', true, false],
      ['8', false, true],
    ]);
    fireEvent.click(screen.getByTestId('capability-policy-settle-pending'));
    await waitFor(() => expect(settlePendingRequests).toHaveBeenCalledWith(['7'], undefined));
    expect((await screen.findByTestId('capability-policy-notice')).textContent).toContain(
      'Approved 1 pending request as your own approval',
    );
  });

  it('says another change was saved first when the revision is stale, and writes nothing more', async () => {
    patchCapabilityPolicy.mockRejectedValue(
      Object.assign(new Error('the policy is at revision 4, not 3'), { status: 409 }),
    );
    renderPage();
    await screen.findAllByTestId('capability-policy-row');
    fireEvent.input(screen.getByTestId('capability-policy-entry-key'), {
      target: { value: 'sign' },
    });
    fireEvent.click(screen.getByTestId('capability-policy-entry-apply'));
    fireEvent.click(screen.getByTestId('capability-policy-review'));
    await screen.findByTestId('capability-policy-review-panel');
    fireEvent.click(screen.getByTestId('capability-policy-save'));
    expect((await screen.findByTestId('capability-policy-error')).textContent).toContain(
      'Another change was saved first',
    );
    expect(listPendingSettlements).not.toHaveBeenCalled();
  });

  it('shows a policy-settled request card with the revision, key, countdown and Cancel', async () => {
    const request: ApprovalRequest = {
      id: '12',
      status: 'pending',
      category: 'publication.approve',
      step: {
        kind: 'message',
        summary: 'Send the quote request',
        counterparty: 'seller@example.test',
        text: 'Hello',
      },
      createdAt: '2026-11-24T10:00:00.000Z',
      pendingPolicy: {
        policyId: '3',
        settlement: {
          scope: 'workspace',
          revision: 4,
          key: 'message_new',
          context: 'session',
          effect: 'unattended',
        },
        capabilities: ['message_new'],
        uses: ['message_new'],
        runsAt: '2026-11-24T10:10:00.000Z',
      },
      audit: [],
      links: { self: '', decision: '', withdraw: '' },
    } as ApprovalRequest;
    const withdraw = vi.fn(async () => ({}));
    const vm = new ApprovalRequestVM({ initialRequests: [request], withdrawRequest: withdraw });
    render(() => (
      <ApprovalRequestCard vm={vm} now={() => Date.parse('2026-11-24T10:05:00.000Z')} />
    ));
    expect(screen.getByTestId('approval-request-settled-by').textContent).toBe(
      'Settled by policy (revision 4, key message_new)',
    );
    expect(screen.getByTestId('approval-request-countdown').textContent).toContain('in 5m');
    expect(screen.queryByTestId('approval-request-approve')).toBeNull();
    fireEvent.click(screen.getByTestId('approval-request-cancel-step'));
    await waitFor(() => expect(withdraw).toHaveBeenCalledWith('12'));
  });
});
