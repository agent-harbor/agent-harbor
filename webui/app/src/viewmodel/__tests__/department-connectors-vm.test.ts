/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Department Connectors view-model (Department SaaS Connectors M6). Pure
 * functions over catalog fixtures; the services passed to
 * `loadDepartmentConnectors` are plain functions returning those fixtures,
 * because the view-model's contract is "group what the two catalog calls
 * answered" and the endpoint itself is tested over a real server in
 * `crates/ah-rest-server/tests/connector_catalog.rs`.
 */

import { describe, expect, it } from 'vitest';
import {
  connectorCard,
  departmentGroupOf,
  groupDepartmentConnectors,
  loadDepartmentConnectors,
  presetGroupOf,
  summarizeAccessMode,
} from '../department-connectors-vm';
import {
  CONNECTORS,
  DOCUSIGN_PANDADOC,
  HR_CONNECTOR,
  HUBSPOT_CRM,
  LEGAL_SUITE,
  MERCURY_BREX,
  NOTION_KNOWLEDGE,
  PRESETS,
  STRIPE_FINANCE,
} from '~/test/fixtures/department-connectors';

describe('departmentGroupOf', () => {
  it('maps the spec departments to their groups and anything else to other', () => {
    expect(departmentGroupOf('finance')).toBe('finance');
    expect(departmentGroupOf('marketing')).toBe('marketing');
    expect(departmentGroupOf('legal')).toBe('legal');
    expect(departmentGroupOf('ops')).toBe('legal');
    expect(departmentGroupOf('hr')).toBe('other');
    expect(departmentGroupOf('')).toBe('other');
  });
});

describe('summarizeAccessMode', () => {
  it('reports a selectable mode with its option and choices', () => {
    expect(summarizeAccessMode(STRIPE_FINANCE)).toEqual({
      mode: 'write-gated',
      selectable: true,
      option: 'access_mode',
      values: ['read-only', 'write-gated'],
    });
  });

  it('reports a fixed mode as not selectable', () => {
    expect(summarizeAccessMode(DOCUSIGN_PANDADOC)).toEqual({
      mode: 'read-only',
      selectable: false,
      option: undefined,
      values: ['read-only'],
    });
  });

  it('reports no mode when the manifest declares none', () => {
    expect(summarizeAccessMode(HR_CONNECTOR)).toEqual({ selectable: false, values: [] });
  });
});

describe('connectorCard', () => {
  it('summarises the tiers, deduplicating approval categories', () => {
    const card = connectorCard(STRIPE_FINANCE)!;
    expect(card.department).toBe('finance');
    expect(card.allowedEgressHosts).toEqual(['api.stripe.com', 'files.stripe.com']);
    expect(card.writeGatedTools.map(t => t.tool)).toEqual([
      'stripe.refunds.create',
      'stripe.disputes.submit_evidence',
    ]);
    expect(card.approvalCategories).toEqual(['spend.approve']);
    expect(card.credentials.map(c => c.name)).toEqual(['stripe-restricted-key']);
    expect(card.executorCredentials.map(c => c.name)).toEqual(['stripe-write-key']);
    expect(card.forbidsAllOtherTools).toBe(false);
  });

  it('separates the forbid-all entry from named forbidden tools', () => {
    const card = connectorCard(MERCURY_BREX)!;
    expect(card.forbiddenTools).toEqual([]);
    expect(card.forbidsAllOtherTools).toBe(true);
  });

  it('falls back to the name for a missing title and has no card without a policy', () => {
    expect(connectorCard(HR_CONNECTOR)!.title).toBe('acme-hris');
    // An entry with no declared credentials has empty lists, never undefined.
    expect(connectorCard(HR_CONNECTOR)!.credentials).toEqual([]);
    expect(connectorCard(HR_CONNECTOR)!.executorCredentials).toEqual([]);
    expect(connectorCard(LEGAL_SUITE)).toBeUndefined();
  });
});

describe('presetGroupOf', () => {
  const byName = new Map(
    [DOCUSIGN_PANDADOC, NOTION_KNOWLEDGE, STRIPE_FINANCE].map(e => [e.name, connectorCard(e)!]),
  );

  it('places a preset in the group its listed members share', () => {
    // google-workspace-docs is not listed; the two listed members are legal and ops.
    expect(presetGroupOf(LEGAL_SUITE, byName)).toBe('legal');
  });

  it('places a preset spanning groups, or with no listed member, in other', () => {
    expect(
      presetGroupOf({ ...LEGAL_SUITE, dependsOn: ['stripe-finance', 'notion-knowledge'] }, byName),
    ).toBe('other');
    expect(presetGroupOf({ ...LEGAL_SUITE, dependsOn: ['nothing-listed'] }, byName)).toBe('other');
  });
});

describe('groupDepartmentConnectors', () => {
  it('orders the spec groups first and other departments last, omitting empty groups', () => {
    const groups = groupDepartmentConnectors(CONNECTORS.extensions, PRESETS.extensions);
    expect(groups.map(g => g.title)).toEqual([
      'Finance & Billing',
      'Marketing & CRM',
      'Legal & Knowledge',
      'Other Departments',
    ]);
    const [finance, marketing, legal, other] = groups;
    expect(finance!.connectors.map(c => c.name)).toEqual([
      'mercury-brex-treasury',
      'quickbooks-accounting',
      'stripe-finance',
    ]);
    expect(marketing!.connectors.map(c => c.name)).toEqual(['hubspot-crm']);
    expect(legal!.connectors.map(c => c.name)).toEqual([
      'docusign-pandadoc-legal',
      'notion-knowledge',
    ]);
    expect(legal!.departments).toEqual(['legal', 'ops']);
    expect(legal!.presets.map(p => p.name)).toEqual(['legal-suite']);
    expect(legal!.presets[0]!.members).toEqual([
      { name: 'docusign-pandadoc-legal', title: DOCUSIGN_PANDADOC.title, listed: true },
      { name: 'google-workspace-docs', title: undefined, listed: false },
      { name: 'notion-knowledge', title: NOTION_KNOWLEDGE.title, listed: true },
    ]);
    expect(other!.connectors.map(c => c.name)).toEqual(['acme-hris']);
    expect(other!.departments).toEqual(['hr']);

    expect(groupDepartmentConnectors([HUBSPOT_CRM], []).map(g => g.id)).toEqual(['marketing']);
    expect(groupDepartmentConnectors([], [])).toEqual([]);
  });
});

describe('loadDepartmentConnectors', () => {
  it('groups both catalogs and merges their problems', async () => {
    const state = await loadDepartmentConnectors({
      listSaasConnectors: async () => ({ ...CONNECTORS, problems: ['bad a', 'shared'] }),
      listDepartmentPresets: async () => ({ ...PRESETS, problems: ['shared'] }),
    });
    expect(state.groups).toHaveLength(4);
    expect(state.problems).toEqual(['bad a', 'shared']);
  });

  it('rejects when either catalog fails', async () => {
    await expect(
      loadDepartmentConnectors({
        listSaasConnectors: async () => CONNECTORS,
        listDepartmentPresets: async () => {
          throw new Error('boom');
        },
      }),
    ).rejects.toThrow('boom');
  });
});
