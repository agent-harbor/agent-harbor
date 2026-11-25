/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * StatusRowChips component tests (WPAR-AREQ1 and WPAR-AREQ2 of
 * specs/WebUI-PRD.md; popups per specs/Session-Viewer-Status-Bar.md § Popups):
 * the chips are buttons in the status row's order, a click opens the popup
 * anchored to it, the popup takes the focus and keeps Tab inside, and `Esc` or
 * a click outside closes it; a new frame changes the open popup in place.
 *
 * Nothing is mocked: the component renders in jsdom from the real
 * `StatusChipsVM` over the shared fixture (the Rust fixture's literals); the
 * ViewModel's services are a stub that is never asked for anything here (the
 * test pushes frames through the stream handler it was given), as the
 * ViewModel's own test justifies.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import type { UsageSummaryHandlers } from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';
import {
  replayedSessionSummary,
  planSessionSummary,
  noUsageSourceSummary,
} from '@agent-harbor/webui-shared/viewmodel/__fixtures__/usage-summary';
import { StatusRowChips } from '@agent-harbor/webui-shared/components/task-details/StatusRowChips';
import { StatusChipsVM } from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';

/** The component over a real ViewModel; `push` delivers a frame like the stream. */
function mountChips() {
  let handlers: UsageSummaryHandlers | undefined;
  const writes: boolean[] = [];
  const vm = new StatusChipsVM({
    readShowRealCost: async () => undefined,
    writeShowRealCost: async value => {
      writes.push(value);
    },
    openStream: (_id, streamHandlers) => {
      handlers = streamHandlers;
      return () => undefined;
    },
  });
  const [version, setVersion] = createSignal(0);
  vm.subscribe(() => setVersion(v => v + 1));
  vm.connect('ses-1');
  const read = <T,>(value: () => T): T => {
    version();
    return value();
  };
  render(() => (
    <div>
      <button type="button" data-testid="outside">
        outside
      </button>
      <StatusRowChips
        chips={read(() => vm.chips)}
        costPopup={read(() => vm.costPopup)}
        contextPopup={read(() => vm.contextPopup)}
        onShowRealCostChange={value => void vm.setShowRealCost(value)}
        preferenceError={read(() => vm.state.preferenceError)}
      />
    </div>
  ));
  return {
    vm,
    writes,
    push: (summary: Parameters<UsageSummaryHandlers['onSnapshot']>[0]) =>
      handlers!.onSnapshot(summary),
  };
}

const tick = async () => {
  for (let i = 0; i < 3; i += 1) await Promise.resolve();
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe('StatusRowChips', () => {
  it('renders nothing without a usage source and the three chips with one, in order', async () => {
    const { push } = mountChips();
    expect(screen.queryByTestId('status-chip-cost')).toBeNull();
    push(noUsageSourceSummary());
    await tick();
    expect(screen.queryByTestId('status-chip-cost')).toBeNull();

    push(replayedSessionSummary());
    await tick();
    const chips = ['cost', 'rate', 'context'].map(id => screen.getByTestId(`status-chip-${id}`));
    expect(chips.map(chip => chip.textContent)).toEqual(['$0.61', '$2.49/h', '3% ctx']);
    expect(chips.every(chip => chip.tagName === 'BUTTON')).toBe(true);
    expect(chips.every(chip => chip.getAttribute('aria-haspopup') === 'dialog')).toBe(true);
    // Document order is the status row's order.
    expect(
      chips[0]!.compareDocumentPosition(chips[1]!) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(
      chips[1]!.compareDocumentPosition(chips[2]!) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it('a click on the cost chip opens the cost popup with both figures and focuses its checkbox', async () => {
    const { push } = mountChips();
    push(planSessionSummary());
    await tick();
    const cost = screen.getByTestId('status-chip-cost');
    expect(cost.getAttribute('aria-expanded')).toBe('false');

    await fireEvent.click(cost);
    await tick();
    const popup = screen.getByTestId('cost-popup');
    expect(popup.getAttribute('role')).toBe('dialog');
    expect(cost.getAttribute('aria-expanded')).toBe('true');
    expect(cost.getAttribute('aria-controls')).toBe(popup.id);
    expect(screen.getByTestId('cost-popup-figure-real').textContent).toContain('~$0.41');
    expect(screen.getByTestId('cost-popup-figure-api-equivalent').textContent).toContain('$0.61');
    // WUI-AREQ1: the real figure is the subscription-equivalent one, the other is
    // labelled as an API-rate equivalent, each name with its tooltip.
    const name = (figure: string) =>
      screen.getByTestId(`cost-popup-figure-${figure}`).querySelector('span[title]');
    expect(name('real')?.textContent).toBe('Real cost');
    expect(name('real')?.getAttribute('title')).toMatch(/^Subscription-equivalent: /);
    expect(name('api-equivalent')?.textContent).toBe('API-equivalent cost');
    expect(name('api-equivalent')?.getAttribute('title')).toMatch(/^API-rate equivalent: /);
    expect(screen.getByTestId('cost-popup-figure-real').textContent).toContain(
      'subscription: share of the plan price (2 requests)',
    );
    // The savings, labelled as savings.
    expect(screen.getByTestId('cost-popup-savings').textContent).toBe('Saved vs API rates~$0.20');
    expect(screen.getByTestId('cost-popup-rate').textContent).toContain('~$1.80/h');
    expect(screen.getByTestId('cost-popup-sparkline').getAttribute('role')).toBe('img');
    // The popup itself takes the focus: no ring on its first setting.
    expect(document.activeElement).toBe(popup);
  });

  it('the rate chip opens the same cost popup; the context chip opens the usage rows', async () => {
    const { push } = mountChips();
    push(replayedSessionSummary());
    await tick();

    await fireEvent.click(screen.getByTestId('status-chip-rate'));
    await tick();
    expect(screen.getByTestId('cost-popup')).toBeTruthy();

    // Only one popup is open: the context chip's replaces it.
    await fireEvent.click(screen.getByTestId('status-chip-context'));
    await tick();
    expect(screen.queryByTestId('cost-popup')).toBeNull();
    expect(screen.getByTestId('context-popup-occupancy').textContent).toBe(
      '3% of 1M (33,400 tokens)',
    );
    expect(screen.getByTestId('context-popup-usage').textContent).toContain('Cached30,000');
    expect(screen.getByTestId('context-popup-compactions').textContent).toContain('#11% → 3%');
  });

  it('Esc closes the popup and returns the focus to the chip; so does a click outside', async () => {
    const { push } = mountChips();
    push(replayedSessionSummary());
    await tick();
    const cost = screen.getByTestId('status-chip-cost');

    await fireEvent.click(cost);
    await tick();
    expect(screen.getByTestId('cost-popup')).toBeTruthy();
    await fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(screen.queryByTestId('cost-popup')).toBeNull();
    expect(document.activeElement).toBe(cost);

    await fireEvent.click(cost);
    await tick();
    expect(screen.getByTestId('cost-popup')).toBeTruthy();
    // A press inside the popup keeps it open.
    await fireEvent.pointerDown(screen.getByTestId('cost-popup'));
    expect(screen.getByTestId('cost-popup')).toBeTruthy();
    await fireEvent.pointerDown(screen.getByTestId('outside'));
    expect(screen.queryByTestId('cost-popup')).toBeNull();
  });

  it('a second click on the chip closes its popup', async () => {
    const { push } = mountChips();
    push(replayedSessionSummary());
    await tick();
    const cost = screen.getByTestId('status-chip-cost');
    await fireEvent.click(cost);
    await tick();
    await fireEvent.click(cost);
    expect(screen.queryByTestId('cost-popup')).toBeNull();
  });

  it('keeps Tab inside the popup', async () => {
    const { push } = mountChips();
    push(replayedSessionSummary());
    await tick();
    await fireEvent.click(screen.getByTestId('status-chip-cost'));
    await tick();
    const checkbox = screen.getByTestId('show-real-cost-checkbox');
    expect(document.activeElement).toBe(screen.getByTestId('cost-popup'));
    checkbox.focus();
    // The checkbox is the popup's only control: Tab and Shift+Tab stay on it.
    const tab = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
    checkbox.dispatchEvent(tab);
    expect(tab.defaultPrevented).toBe(true);
    const back = new KeyboardEvent('keydown', {
      key: 'Tab',
      shiftKey: true,
      bubbles: true,
      cancelable: true,
    });
    checkbox.dispatchEvent(back);
    expect(back.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(checkbox);
  });

  it('the checkbox switches both chips at once and writes the choice', async () => {
    const { push, writes } = mountChips();
    push(planSessionSummary());
    await tick();
    await fireEvent.click(screen.getByTestId('status-chip-cost'));
    await tick();
    const checkbox = screen.getByTestId('show-real-cost-checkbox') as HTMLInputElement;
    expect(checkbox.checked).toBe(true);

    await fireEvent.click(checkbox);
    await tick();
    expect(writes).toEqual([false]);
    // The API-rate figure is labelled wherever it is shown (WUI-AREQ1).
    expect(screen.getByTestId('status-chip-cost').textContent).toBe('$0.61 API');
    expect(screen.getByTestId('status-chip-rate').textContent).toBe('$2.49/h API');
    expect(screen.getByTestId('status-chip-cost').getAttribute('title')).toMatch(
      /^API-rate equivalent/,
    );
    expect((screen.getByTestId('show-real-cost-checkbox') as HTMLInputElement).checked).toBe(false);
  });

  it('a new frame updates the open popup and the chips without closing it or moving the focus', async () => {
    const { push } = mountChips();
    push(replayedSessionSummary());
    await tick();
    await fireEvent.click(screen.getByTestId('status-chip-context'));
    await tick();
    const popup = screen.getByTestId('context-popup');
    expect(screen.getByTestId('context-popup-occupancy').textContent).toContain('3% of 1M');

    const busy = replayedSessionSummary();
    busy.context = { ...busy.context!, percent: 91, tokens: 910_000 };
    push(busy);
    await tick();
    expect(screen.getByTestId('context-popup')).toBe(popup);
    expect(screen.getByTestId('context-popup-occupancy').textContent).toBe(
      '91% of 1M (910,000 tokens)',
    );
    expect(screen.getByTestId('status-chip-context').textContent).toBe('91% ctx');
  });

  it('closes the popup when the usage source goes away', async () => {
    const { push } = mountChips();
    push(replayedSessionSummary());
    await tick();
    await fireEvent.click(screen.getByTestId('status-chip-cost'));
    await tick();
    push(noUsageSourceSummary());
    await tick();
    expect(screen.queryByTestId('cost-popup')).toBeNull();
    expect(screen.queryByTestId('status-chip-cost')).toBeNull();
  });
});

describe('split chips and the cost popup extra (the instructions card, operator 2026-11-19)', () => {
  const props = (summary: ReturnType<typeof planSessionSummary> | null) => {
    const vm = new StatusChipsVM({
      readShowRealCost: async () => undefined,
      writeShowRealCost: async () => undefined,
      openStream: (_id, handlers) => {
        if (summary) queueMicrotask(() => handlers.onSnapshot(summary));
        return () => undefined;
      },
    });
    vm.connect('ses-1');
    return vm;
  };

  it('draws only the spend chips, or only the context chip', async () => {
    const vm = props(planSessionSummary());
    await tick();
    render(() => (
      <>
        <div data-testid="left">
          <StatusRowChips
            only="spend"
            chips={vm.chips}
            costPopup={vm.costPopup}
            contextPopup={vm.contextPopup}
            onShowRealCostChange={() => undefined}
          />
        </div>
        <div data-testid="right">
          <StatusRowChips
            only="context"
            chips={vm.chips}
            costPopup={vm.costPopup}
            contextPopup={vm.contextPopup}
            onShowRealCostChange={() => undefined}
          />
        </div>
      </>
    ));
    const ids = (testId: string) =>
      [...screen.getByTestId(testId).querySelectorAll('[data-testid^="status-chip-"]')].map(chip =>
        chip.getAttribute('data-testid'),
      );
    expect(ids('left')).toEqual(['status-chip-cost', 'status-chip-rate']);
    expect(ids('right')).toEqual(['status-chip-context']);
  });

  it('shows a "$ —" spend chip before any usage when the cost popup has an extra, and the extra in it', () => {
    render(() => (
      <StatusRowChips
        only="spend"
        chips={[]}
        costPopup={null}
        contextPopup={null}
        onShowRealCostChange={() => undefined}
        costPopupExtra={<p data-testid="the-extra">Agents</p>}
      />
    ));
    const chip = screen.getByTestId('status-chip-cost');
    expect(chip.textContent).toBe('$ —');
    fireEvent.click(chip);
    expect(screen.getByTestId('cost-popup').contains(screen.getByTestId('the-extra'))).toBe(true);
  });
});
