/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The pure helpers of the capability policy page (APR-AREQ11): one row per
 * capability, or one per tier where its tiers' effects differ; the merge
 * patch from the policy read to the draft.
 */

import { describe, expect, it } from 'vitest';
import type { CapabilitySummary } from '@agent-harbor/rest-client';
import {
  CapabilityPolicyVM,
  isLoosening,
  policyRows,
  type CapabilityPolicyApi,
} from './capability-policy-vm.js';

const read = (
  tier: string,
  effect: 'unattended' | 'approval',
): NonNullable<CapabilitySummary['effects']>[number] => ({
  capability: 'cms.posts.read',
  tier,
  class: 'read',
  session: { effect, source: { kind: 'preset', preset: 'standard', key: `tier:${tier}` } },
});

describe('capability policy rows', () => {
  it('shows one row per tier only where the tiers differ', () => {
    const differing: CapabilitySummary = {
      name: 'cms.posts.read',
      family: 'cms',
      class: 'read',
      bundle: 'publication.approve',
      defaultCancelWindowSeconds: 0,
      limitFields: [],
      tiers: ['read_only', 'write_gated'],
      hasTriggerOperation: true,
      effects: [read('read_only', 'unattended'), read('write_gated', 'approval')],
    };
    const rows = policyRows([differing], []);
    expect(rows.map(row => [row.tier, row.session.effect])).toEqual([
      ['read_only', 'unattended'],
      ['write_gated', 'approval'],
    ]);
    const same = {
      ...differing,
      effects: [read('read_only', 'approval'), read('write_gated', 'approval')],
    };
    expect(policyRows([same], []).map(row => row.tier)).toEqual([undefined]);
  });

  it('knows a loosening from a tightening', () => {
    expect(
      isLoosening([
        { capability: 'pay', context: 'session', before: 'approval', after: 'unattended' },
      ]),
    ).toBe(true);
    expect(
      isLoosening([{ capability: 'pay', context: 'session', before: 'approval', after: 'denied' }]),
    ).toBe(false);
  });

  it('patches only what the draft changed, removing an entry with null', async () => {
    const api: CapabilityPolicyApi = {
      getPolicy: async () => [
        {
          scope: 'org',
          inherited: false,
          revision: 0,
          ceiling: [],
          defaults: [],
          profiles: {},
          templates: {},
          preset: 'standard',
          effects: {},
          cap: {},
          audit: [],
        },
        {
          scope: 'workspace',
          inherited: false,
          revision: 2,
          ceiling: [],
          defaults: [],
          profiles: {},
          templates: {},
          preset: 'standard',
          effects: { message_new: { effect: 'unattended' }, solve_captcha: { effect: 'approval' } },
          cap: {},
          audit: [],
        },
      ],
      listCapabilities: async () => [],
      listPresets: async () => [],
      preview: async () => ({
        change: {
          credential: '',
          revisionBefore: 2,
          revisionAfter: 3,
          entries: [],
          fields: [],
          effective: [],
        },
        uncapped: [],
      }),
      patch: async () => {
        throw new Error('not reached');
      },
      listPendingSettlements: async () => ({ revision: 2, items: [] }),
      settlePending: async (_ids: string[]) => ({ revision: 2, items: [] }),
    };
    const vm = new CapabilityPolicyVM(api);
    await vm.load();
    expect(vm.dirty).toBe(false);
    vm.removeEntry('solve_captcha');
    vm.setEntry('sign', { effect: 'denied' });
    expect(vm.patch()).toEqual({ effects: { solve_captcha: null, sign: { effect: 'denied' } } });
  });
});
