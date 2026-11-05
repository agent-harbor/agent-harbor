/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the Workspace Template Picker view-model (Workspace-Templates
 * M6). No mocks except the two host seams the view-model is built around
 * (`loadTemplates`, `submit`), which are plain functions supplied by the caller.
 * The dialog itself is covered in `routes/(app)/__tests__/org-chart.test.tsx`.
 */

import { describe, expect, it, vi } from 'vitest';

import { templateCatalog } from '~/test/fixtures/org-chart';
import {
  TemplatePickerVM,
  groupTemplates,
  initCommand,
  interpolateOptions,
  previewTemplate,
  shellQuote,
  validateOverrides,
} from '../workspace-template-picker-vm';

const [solo, zero] = templateCatalog().extensions as [
  ReturnType<typeof templateCatalog>['extensions'][number],
  ReturnType<typeof templateCatalog>['extensions'][number],
];

describe('overrides', () => {
  it('validates each option type the way --set does', () => {
    expect(validateOverrides(solo, { monthly_spend_cap_usd: '4000' })).toEqual([]);
    expect(validateOverrides(solo, { monthly_spend_cap_usd: '40.5' })).toEqual([
      'monthly_spend_cap_usd must be an integer',
    ]);
    expect(validateOverrides(solo, { promote_mode: 'sometimes' })).toEqual([
      'promote_mode must be one of: manual, automatic',
    ]);
    expect(validateOverrides(solo, { nope: '1' })).toEqual([
      'nope is not an option of solo-full-company',
    ]);
    // An empty value clears the override rather than failing it.
    expect(validateOverrides(solo, { monthly_spend_cap_usd: '' })).toEqual([]);
  });

  it('requires a value for a required option without a default', () => {
    const template = { ...zero, options: [{ key: 'k', type: 'string', required: true }] };
    expect(validateOverrides(template, {})).toEqual(['k is required']);
    expect(validateOverrides(template, { k: 'v' })).toEqual([]);
  });

  it('interpolates ${options.*} and leaves an unresolved reference visible', () => {
    expect(interpolateOptions('${options.monthly_spend_cap_usd}', solo, {})).toBe('2500');
    expect(
      interpolateOptions('${options.monthly_spend_cap_usd}', solo, { monthly_spend_cap_usd: '9' }),
    ).toBe('9');
    expect(interpolateOptions('${options.missing}', solo, {})).toBe('${options.missing}');
  });
});

describe('preview and command', () => {
  it('applies overrides to cron expressions and spend envelopes', () => {
    const preview = previewTemplate(solo, { daily_briefing_cron: '30 7 * * *' }, [
      'stripe-finance',
    ]);
    expect(preview.schedules[0]?.cronResolved).toBe('30 7 * * *');
    expect(preview.roles.find(r => r.id === 'finance_lead')?.monthlySpendResolved).toBe('2500');
    expect(preview.roles.find(r => r.id === 'founder_owner')?.monthlySpendResolved).toBe(
      'unlimited',
    );
    expect(preview.settings.find(s => s.key === 'daily_briefing_cron')?.overridden).toBe(true);
    expect(preview.settings.find(s => s.key === 'promote_mode')?.overridden).toBe(false);
    expect(preview.connectors).toEqual(['stripe-finance']);
  });

  it('quotes the CLI invocation so it can be pasted into a shell', () => {
    expect(shellQuote('plain-name_1')).toBe('plain-name_1');
    expect(shellQuote("it's")).toBe("'it'\\''s'");
    expect(shellQuote('a b')).toBe("'a b'");
    expect(initCommand('', 'zero-human-company', {}, [])).toBe(
      'ah workspace init --template zero-human-company',
    );
    expect(initCommand(' Acme ', 'solo-full-company', { k: '' }, ['c'])).toBe(
      'ah workspace init --template solo-full-company --name Acme --with c',
    );
  });

  it('groups templates by operating model and omits an empty group', () => {
    expect(groupTemplates(templateCatalog().extensions).map(g => g.mode)).toEqual([
      'department-owner',
      'zero-human',
    ]);
    expect(groupTemplates([zero]).map(g => g.mode)).toEqual(['zero-human']);
  });
});

describe('TemplatePickerVM', () => {
  const make = (submit = vi.fn().mockResolvedValue({ notice: 'ok' })) => ({
    submit,
    vm: new TemplatePickerVM({ loadTemplates: async () => templateCatalog(), submit }),
  });

  it("does not carry one template's overrides and connectors to another", async () => {
    const { vm } = make();
    await vm.load();
    vm.selectTemplate('solo-full-company');
    vm.setOverride('promote_mode', 'automatic');
    vm.toggleConnector('stripe-finance');
    vm.selectTemplate('zero-human-company');
    expect(vm.getState().overrides).toEqual({});
    expect(vm.getState().connectors).toEqual([]);
  });

  it('blocks a submit until a template, a name and valid options are chosen', async () => {
    const { vm, submit } = make();
    await vm.load();
    expect(vm.submitBlockedReason()).toBe('Choose a template');
    vm.selectTemplate('zero-human-company');
    expect(vm.submitBlockedReason()).toBe('Name the workspace');
    vm.setName('Autonomo');
    expect(vm.submitBlockedReason()).toBeUndefined();
    vm.setOverride('min_review_vendors', 'x');
    expect(vm.submitBlockedReason()).toBe('min_review_vendors must be an integer');
    await vm.submit();
    expect(submit).not.toHaveBeenCalled();
    expect(vm.getState().submitError).toBe('min_review_vendors must be an integer');
  });

  it('submits the selection and keeps the dialog state on failure', async () => {
    const submit = vi
      .fn()
      .mockRejectedValueOnce(new Error('boom'))
      .mockResolvedValueOnce({ workspaceId: 'ws_1' });
    const { vm } = make(submit);
    await vm.load();
    vm.selectTemplate('zero-human-company');
    vm.setName('Autonomo');
    await vm.submit();
    expect(vm.getState().submitError).toBe('boom');
    expect(vm.getState().result).toBeUndefined();
    await vm.submit();
    expect(vm.getState().result?.workspaceId).toBe('ws_1');
    expect(submit).toHaveBeenLastCalledWith({
      name: 'Autonomo',
      template: 'zero-human-company',
      overrides: {},
      connectors: [],
      command: 'ah workspace init --template zero-human-company --name Autonomo',
    });
  });

  it('reports a catalog that cannot be loaded', async () => {
    const vm = new TemplatePickerVM({
      loadTemplates: async () => {
        throw new Error('offline');
      },
      submit: vi.fn(),
    });
    await vm.load();
    expect(vm.getState().loadError).toBe('offline');
    expect(vm.getState().loading).toBe(false);
  });
});
