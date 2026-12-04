/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The runway chip and the account popup of StatusRowChips, with Switch Account
 * and the picker's confirm step (WPAR-AREQ3 and WPAR-AREQ4 of
 * specs/WebUI-PRD.md; § Account popup of specs/Session-Viewer-Status-Bar.md).
 *
 * Mocks, justified: the component renders in jsdom from the real
 * `AccountPopupVM`; only its services are stubs that answer the contract's
 * fixtures (the TUI tests' served answers) and record what was sent, because the
 * routes are covered by the Rust suites and the page in a browser by the
 * Playwright spec `status-row-parity-account-switch.spec.ts`. The cost the
 * confirmation states is a variable the test sets, as the breakdown endpoint's
 * answer is covered by `context-breakdown-vm.test.ts`.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import type {
  AccountLimits,
  AccountLimitsList,
  AccountPickerItems,
  AccountSwitchRequest,
} from '@agent-harbor/rest-client';
import { StatusRowChips } from '@agent-harbor/webui-shared/components/task-details/StatusRowChips';
import {
  AccountPopupVM,
  type AccountPopupServices,
} from '@agent-harbor/webui-shared/viewmodel/account-popup-vm';
import type { ColdCost } from '@agent-harbor/webui-shared/viewmodel/context-breakdown-vm';

const NOW = 1_794_312_000_000;
const MIN = 60_000;

function served(name: string): AccountLimits {
  const window = (kind: string, used: number, resetInMin: number) => ({
    window_kind: kind,
    scope: '',
    label: null,
    used_percent: used,
    used: null,
    limit_value: null,
    unit: null,
    status: 'ok',
    reset_at_ms: NOW + resetInMin * MIN,
    window_seconds: null,
    observed_at_ms: NOW,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: null,
    device_id: 'laptop',
  });
  return {
    account_id: `claude:${name}`,
    agent: 'claude',
    name,
    limit_provider: 'anthropic',
    plan_tier: 'max_20x',
    signed_in: 'signed_in',
    availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
    windows: [window('rolling_5h', 62, 160), window('weekly', 31, 4560)],
    credentials: [],
    collectors: [],
    no_limit_source: false,
    runway: {
      rolling_5h: { state: 'exhausts_at', at_ms: NOW + 100 * MIN, rate_pct_per_hour: 22.8 },
      weekly: { state: 'not_before_reset', at_ms: null, rate_pct_per_hour: 1.2 },
      binding: 'rolling_5h',
    },
  } as unknown as AccountLimits;
}

function picker(pinned: boolean): AccountPickerItems {
  return {
    agent: 'claude',
    pinned,
    strategies: [
      { name: 'balanced', title: 'Balanced (default)', description: 'd1', default: true },
      { name: 'highest-limit', title: 'Highest limit', description: 'd2', default: false },
    ],
    accounts: [
      {
        account: 'work-api',
        plan: 'Claude Max 20x',
        authMode: 'subscription',
        current: true,
        headroom: { window: '5h', remainingFraction: 0.38 },
        resetsAtMs: NOW + 160 * MIN,
        disabled: { reason: 'current', message: "this session's account now" },
      },
      {
        account: 'backup',
        plan: 'Claude Pro',
        authMode: 'subscription',
        current: false,
        headroom: { window: '5h', remainingFraction: 0.64 },
        resetsAtMs: NOW + 65 * MIN,
        disabled: null,
      },
      {
        account: 'spare',
        plan: 'Claude Max 5x',
        authMode: 'subscription',
        current: false,
        headroom: { window: 'weekly', remainingFraction: 0 },
        resetsAtMs: NOW + 3000 * MIN,
        disabled: { reason: 'limited', message: 'weekly limit, resets in 2d 1h' },
      },
    ],
  };
}

const settle = async () => {
  for (let i = 0; i < 12; i += 1) await Promise.resolve();
};

function mountAccount(
  options: { pinned?: boolean; initialOpen?: 'cost' | 'context' | 'account' } = {},
) {
  const sent: AccountSwitchRequest[] = [];
  const services: AccountPopupServices = {
    listAccountLimits: async () =>
      ({ now_ms: NOW, accounts: [served('work-api'), served('backup')] }) as AccountLimitsList,
    getAccountPicker: async () => picker(options.pinned ?? false),
    postAccountSwitch: async (_session, request) => {
      sent.push(request);
      return { previous_account: 'work-api', account: 'backup' };
    },
    now: () => NOW,
  };
  let cost: ColdCost = { kind: 'warm', microUsd: 79_240 };
  const vm = new AccountPopupVM(services, { coldCost: () => cost, ask: () => undefined });
  vm.setSession('ses-1');
  vm.observe({ type: 'llm_usage', account: 'work-api', completedAtMs: NOW });
  const [version, setVersion] = createSignal(0);
  vm.subscribe(() => setVersion(v => v + 1));
  const read = <T,>(value: () => T): T => {
    version();
    return value();
  };
  render(() => (
    <div>
      <StatusRowChips
        chips={[
          { id: 'cost', text: '$0.61', ariaLabel: 'cost' },
          { id: 'context', text: '3% ctx', ariaLabel: 'context' },
        ]}
        costPopup={null}
        contextPopup={null}
        onShowRealCostChange={() => undefined}
        {...(options.initialOpen ? { initialOpen: options.initialOpen } : {})}
        account={{
          segment: read(() => vm.segment()),
          rows: read(() => vm.rows()),
          button: read(() => vm.switchButton()),
          notes: read(() => vm.notes()),
          picker: read(() => vm.switchPicker),
          costRows: read(() => vm.costRows()),
          onOpen: () => vm.open(),
          onSwitch: () => void vm.beginSwitch(),
        }}
      />
    </div>
  ));
  return { vm, sent, setCost: (next: ColdCost) => (cost = next) };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

async function openPopup() {
  await settle();
  fireEvent.click(screen.getByTestId('status-chip-runway'));
  await settle();
  return screen.getByTestId('account-popup');
}

describe('the runway chip and the account popup', () => {
  // M9e, the app's fallback (`?panel=account`): the popup the page opens with is
  // the account popup even though the runway chip arrives after the page mounts,
  // once the account limits are read.
  it('an account popup asked for with the page opens when the runway chip arrives', async () => {
    mountAccount({ initialOpen: 'account' });
    expect(screen.queryByTestId('status-chip-runway')).toBeNull();
    await settle();
    expect(screen.getByTestId('status-chip-runway')).toBeTruthy();
    await settle();
    expect(screen.getByTestId('account-popup')).toBeTruthy();
  });

  it('draws the chip between the spend chips and the context chip, and opens the popup with a click', async () => {
    mountAccount();
    await settle();
    const chip = screen.getByTestId('status-chip-runway');
    expect(chip.textContent).toBe('⟳ 1h40m');
    expect(chip.getAttribute('aria-haspopup')).toBe('dialog');
    const order = ['cost', 'runway', 'context'].map(id => screen.getByTestId(`status-chip-${id}`));
    expect(
      order[0]!.compareDocumentPosition(order[1]!) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(
      order[1]!.compareDocumentPosition(order[2]!) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    const popup = await openPopup();
    expect(popup.getAttribute('role')).toBe('dialog');
    expect(popup.getAttribute('aria-label')).toBe('Account');
    expect(chip.getAttribute('aria-expanded')).toBe('true');
    // The Switch Account button is the popup's first control and has the focus.
    const button = screen.getByTestId('account-switch-button');
    expect(document.activeElement).toBe(button);
    expect(button.getAttribute('aria-disabled')).toBeNull();
    const labels = screen
      .getAllByTestId('account-popup-figure')
      .map(row => `${row.getAttribute('data-label')}=${row.lastElementChild?.textContent}`);
    expect(labels).toEqual([
      'Plan=Claude Max 20x',
      'Used=62%',
      'Resets in=2h40m',
      'Burn rate=22.8%/h',
      'Runway=1h40m',
      'Used=31%',
      'Resets in=3d4h',
      'Burn rate=1.2%/h',
      'Runway=not before the reset',
      'backup · Claude Pro=64% left (5h) · resets in 1h 5m',
    ]);
  });

  it('Esc closes the popup and returns the focus to the chip', async () => {
    mountAccount();
    await openPopup();
    fireEvent.keyDown(document, { key: 'Escape' });
    await settle();
    expect(screen.queryByTestId('account-popup')).toBeNull();
    expect(document.activeElement).toBe(screen.getByTestId('status-chip-runway'));
  });

  it('a pinned session shows the button aria-disabled with its reason, and a click opens nothing', async () => {
    mountAccount({ pinned: true });
    await openPopup();
    const button = screen.getByTestId('account-switch-button');
    expect(button.getAttribute('aria-disabled')).toBe('true');
    const reason = screen.getByTestId('account-switch-reason');
    expect(reason.textContent).toBe('pinned');
    expect(button.getAttribute('aria-describedby')).toBe(reason.id);
    fireEvent.click(button);
    await settle();
    expect(screen.queryByTestId('account-picker')).toBeNull();
  });
});

describe('Switch Account', () => {
  async function openPicker() {
    const mounted = mountAccount();
    await openPopup();
    fireEvent.click(screen.getByTestId('account-switch-button'));
    await settle();
    return mounted;
  }

  const option = (id: string) =>
    screen
      .getAllByTestId('account-picker-option')
      .find(element => element.getAttribute('data-option-id') === id)!;

  it('opens the picker over the popup with the Auto entries first, and the popup stays open under it', async () => {
    await openPicker();
    expect(screen.getByTestId('account-picker')).toBeTruthy();
    expect(screen.getByTestId('account-popup')).toBeTruthy();
    expect(
      screen
        .getAllByTestId('account-picker-option')
        .map(element => element.getAttribute('data-option-id')),
    ).toEqual([
      'auto:balanced',
      'auto:highest-limit',
      'account:work-api',
      'account:backup',
      'account:spare',
    ]);
    expect(document.activeElement).toBe(screen.getByTestId('account-picker-filter'));
    // The session's own account and the limited one are disabled, with a readable reason.
    for (const id of ['account:work-api', 'account:spare']) {
      const row = option(id);
      expect(row.getAttribute('aria-disabled')).toBe('true');
      expect(document.getElementById(row.getAttribute('aria-describedby')!)?.textContent).not.toBe(
        '',
      );
    }
  });

  it('shows the confirmation with the target and the cost, sends nothing before Confirm, and Back keeps the filter', async () => {
    const { sent } = await openPicker();
    const filter = screen.getByTestId('account-picker-filter') as HTMLInputElement;
    fireEvent.input(filter, { target: { value: 'back' } });
    await settle();
    fireEvent.click(option('account:backup'));
    await settle();

    const confirmation = screen.getByTestId('account-picker-confirm');
    expect(screen.getByTestId('account-picker-confirm-item').textContent).toBe('backup');
    expect(
      screen.getAllByTestId('account-picker-confirm-line').map(line => line.textContent),
    ).toEqual([
      'Switch to backup',
      'The next request rewrites the cached prefix: about ~$0.0792 if the cache is warm',
    ]);
    expect(document.activeElement).toBe(screen.getByTestId('account-picker-confirm-accept'));
    expect(confirmation).toBeTruthy();
    expect(sent).toEqual([]);

    // Esc on the confirmation is Back: the list as it was, the filter kept, nothing sent, and
    // the popup stays open under the picker.
    fireEvent.keyDown(screen.getByTestId('account-picker-confirm-accept'), { key: 'Escape' });
    await settle();
    expect(screen.queryByTestId('account-picker-confirm')).toBeNull();
    expect((screen.getByTestId('account-picker-filter') as HTMLInputElement).value).toBe('back');
    expect(screen.getByTestId('account-popup')).toBeTruthy();
    expect(sent).toEqual([]);

    // Choose again and Confirm: the one request, with the account alone.
    fireEvent.click(option('account:backup'));
    await settle();
    fireEvent.click(screen.getByTestId('account-picker-confirm-accept'));
    await settle();
    expect(sent).toEqual([{ target_account: 'backup' }]);
    expect(screen.queryByTestId('account-picker')).toBeNull();
    expect(screen.getByTestId('account-switch-notes').textContent).toBe(
      'Switched to backup: the next request uses it',
    );
  });

  it('an Auto entry names the account its strategy picks and sends the strategy alone', async () => {
    const { sent } = await openPicker();
    fireEvent.click(option('auto:highest-limit'));
    await settle();
    expect(screen.getAllByTestId('account-picker-confirm-line')[0]!.textContent).toBe(
      'Switch to the account Highest limit picks',
    );
    fireEvent.keyDown(screen.getByTestId('account-picker-confirm-accept'), { key: 'Enter' });
    await settle();
    expect(sent).toEqual([{ strategy: 'highest-limit' }]);
  });

  it('a click on a disabled item chooses nothing, and Escape on the list closes the picker, not the popup', async () => {
    const { sent } = await openPicker();
    fireEvent.click(option('account:spare'));
    await settle();
    expect(screen.queryByTestId('account-picker-confirm')).toBeNull();
    expect(screen.getByTestId('account-picker')).toBeTruthy();
    fireEvent.keyDown(screen.getByTestId('account-picker-filter'), { key: 'Escape' });
    await settle();
    expect(screen.queryByTestId('account-picker')).toBeNull();
    expect(screen.getByTestId('account-popup')).toBeTruthy();
    expect(sent).toEqual([]);
  });

  it('redraws the cost line while the confirmation shows', async () => {
    const { vm, setCost } = await openPicker();
    setCost({ kind: 'counting' });
    fireEvent.click(option('account:backup'));
    await settle();
    expect(screen.getAllByTestId('account-picker-confirm-line')[1]!.textContent).toBe(
      'The next request rewrites the cached prefix: counting…',
    );
    setCost({ kind: 'expired' });
    vm.costChanged();
    await settle();
    expect(screen.getAllByTestId('account-picker-confirm-line')[1]!.textContent).toBe(
      'The next request rewrites the cached prefix: the cache has expired: no extra cost',
    );
  });
});

describe('the cost popup account rows (M16, SVSB-AREQ17, WPAR-AREQ1)', () => {
  it('the spend chip opens the cost popup with Account and Limits first; Account opens the account popup', async () => {
    mountAccount();
    await settle();
    fireEvent.click(screen.getByTestId('status-chip-cost'));
    await settle();
    expect(screen.getByTestId('cost-popup')).toBeTruthy();
    expect(screen.getByTestId('cost-popup-account-name').textContent).toBe('work-api · max_20x');
    const limits = screen.getByTestId('cost-popup-limits');
    expect(limits.textContent).toBe('5h 62%, resets 2h40m\u00a0· week 31%, resets 3d4h');
    expect(limits.getAttribute('data-limited')).toBe('false');
    expect(limits.className).not.toContain('text-status-error');

    fireEvent.click(screen.getByTestId('cost-popup-account-name'));
    await settle();
    expect(screen.queryByTestId('cost-popup')).toBeNull();
    const popup = screen.getByTestId('account-popup');
    expect(popup.getAttribute('aria-label')).toBe('Account');
    // Anchored where the cost popup was: the spend chip is the one expanded.
    expect(screen.getByTestId('status-chip-cost').getAttribute('aria-expanded')).toBe('true');
    expect(screen.getByTestId('status-chip-cost').getAttribute('aria-controls')).toBe(popup.id);
    fireEvent.keyDown(document, { key: 'Escape' });
    await settle();
    expect(screen.queryByTestId('account-popup')).toBeNull();
    expect(document.activeElement).toBe(screen.getByTestId('status-chip-cost'));
  });
});

describe('the cost popup without the account service', () => {
  it('shows no account rows', async () => {
    render(() => (
      <StatusRowChips
        chips={[{ id: 'cost', text: '$0.61', ariaLabel: 'cost' }]}
        costPopup={null}
        contextPopup={null}
        costPopupExtra={<p>extra</p>}
        onShowRealCostChange={() => undefined}
      />
    ));
    await settle();
    fireEvent.click(screen.getByTestId('status-chip-cost'));
    await settle();
    expect(screen.getByTestId('cost-popup')).toBeTruthy();
    expect(screen.queryByTestId('cost-popup-account')).toBeNull();
  });
});
