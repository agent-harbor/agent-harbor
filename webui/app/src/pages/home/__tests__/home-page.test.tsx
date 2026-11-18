/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page (specs/WebUI-PRD.md § Home: the Conversation Page,
 * WHOME-AREQ1..WHOME-AREQ6; specs/WebUI-Task-Details-Page.md TDP-AREQ17) as a
 * View over its ViewModel over fake services (WTA-AREQ3/4). No network: the
 * services are the fixture API with polling off, and navigation is recorded.
 */

import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { HomePageView } from '../HomePageView';
import { createHomePageVM } from '../home-page-vm';
import { createFixtureHomeApi } from '../fixture-api';
import type { HomeServices } from '../services';

afterEach(() => cleanup());

function setup(opts: { conversationId?: string; mocked?: string[] } = {}) {
  const api = createFixtureHomeApi({ replyDelayMs: 0 });
  const navigate = vi.fn();
  const [conversationId] = createSignal(opts.conversationId);
  const services: HomeServices = {
    api,
    mocked: () => opts.mocked ?? [],
    navigate,
    pollMs: 0,
    models: () => ['claude-opus', 'gpt-5'],
  };
  const vm = createHomePageVM(services, { conversationId });
  render(() => (
    <MetaProvider>
      <HomePageView vm={vm} />
    </MetaProvider>
  ));
  return { api, navigate, vm };
}

describe('the new-conversation page (WHOME-AREQ1)', () => {
  it('shows the tree, an empty chat with the input, and the changes sidebar', async () => {
    setup();
    expect(await screen.findByTestId('home-tree')).toBeTruthy();
    expect(screen.getByTestId('home-new-conversation')).toBeTruthy();
    expect(screen.getByTestId('instructions-input')).toBeTruthy();
    expect(screen.getByTestId('home-changes-sidebar')).toBeTruthy();
  });

  it('names no model or repository in the input (WHOME-AREQ4)', async () => {
    setup();
    await screen.findByTestId('instructions-input');
    expect(screen.queryByLabelText('Model selection')).toBeNull();
    expect(screen.queryByTestId('home-send-to-chip')).toBeNull();
  });

  it('lists conversations, then initiatives with per-campaign progress (WHOME-AREQ2)', async () => {
    setup();
    const tree = await screen.findByTestId('home-tree');
    await waitFor(() => expect(tree.querySelectorAll('[data-node="conversation"]').length).toBe(3));
    const groups = [...tree.querySelectorAll('[data-group]')].map(g =>
      g.getAttribute('data-group'),
    );
    expect(groups.slice(0, 2)).toEqual(['conversations', 'initiatives']);
    await waitFor(() =>
      expect(tree.querySelectorAll('[data-testid="campaign-progress"]').length).toBeGreaterThan(1),
    );
  });

  it('expands an initiative down to its campaigns and sessions', async () => {
    setup();
    const tree = await screen.findByTestId('home-tree');
    const toggle = await waitFor(() => {
      const t = tree.querySelector('[data-node="initiative"] [data-testid="tree-toggle"]');
      if (!t) throw new Error('no initiative yet');
      return t as HTMLElement;
    });
    expect(tree.querySelector('[data-node="campaign"]')).toBeNull();
    fireEvent.click(toggle);
    expect(tree.querySelector('[data-node="campaign"]')).toBeTruthy();
  });

  it('opens the current dashboard from the sidebar full-screen button (WHOME-AREQ3)', async () => {
    const { navigate } = setup();
    fireEvent.click(await screen.findByTestId('home-sidebar-fullscreen'));
    expect(navigate).toHaveBeenCalledWith('/dashboard');
  });

  it('starts a Manager conversation from the first message and opens it', async () => {
    const { navigate, api } = setup();
    const input = await screen.findByTestId('instructions-input');
    fireEvent.input(input, { target: { value: 'Plan the home page' } });
    fireEvent.click(screen.getByTestId('submit-button'));
    await waitFor(() => expect(navigate).toHaveBeenCalled());
    const path = navigate.mock.calls[0]![0] as string;
    expect(path).toMatch(/^\/c\//);
    const id = decodeURIComponent(path.slice(3));
    const detail = await api.getConversation(id);
    expect(detail.turns[0]).toMatchObject({ role: 'operator', text: 'Plan the home page' });
  });

  it('opens the Advanced Launch Task dialog with Send to from the settings icon', async () => {
    setup();
    fireEvent.click(await screen.findByTestId('options-button'));
    const select = (await screen.findByTestId('launch-send-to')) as HTMLSelectElement;
    expect([...select.options].map(o => o.value)).toEqual([
      'auto',
      'manager',
      'web-chat',
      'coding-task',
    ]);
    fireEvent.change(select, { target: { value: 'manager' } });
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    const chip = await screen.findByTestId('home-send-to-chip');
    expect(chip.textContent).toContain('Manager conversation');
    fireEvent.click(screen.getByTestId('home-send-to-clear'));
    expect(screen.queryByTestId('home-send-to-chip')).toBeNull();
  });

  it('says which data is a fixture', async () => {
    setup({ mocked: ['conversations'] });
    expect((await screen.findByTestId('home-mock-badge')).textContent).toContain('conversations');
  });
});

describe('a Manager conversation page (TDP-AREQ17)', () => {
  it('shows the turns as a chat and sends the next message to that conversation', async () => {
    const { api } = setup({ conversationId: 'conv-areq-ledger' });
    const chat = await screen.findByTestId('home-chat');
    await waitFor(() => expect(chat.querySelectorAll('[data-turn]').length).toBeGreaterThan(1));
    const before = (await api.getConversation('conv-areq-ledger')).turns.length;
    fireEvent.input(screen.getByTestId('instructions-input'), { target: { value: 'Approve it' } });
    fireEvent.click(screen.getByTestId('submit-button'));
    await waitFor(async () =>
      expect((await api.getConversation('conv-areq-ledger')).turns.length).toBeGreaterThan(before),
    );
    await waitFor(() => expect(chat.textContent).toContain('Approve it'));
  });

  it('marks the open conversation selected in the tree', async () => {
    setup({ conversationId: 'conv-areq-ledger' });
    const tree = await screen.findByTestId('home-tree');
    await waitFor(() =>
      expect(
        tree
          .querySelector('[data-node="conversation"][data-id="conv-areq-ledger"]')
          ?.getAttribute('aria-current'),
      ).toBe('page'),
    );
  });

  it('settles a conversation from its menu, which sinks it below the active ones', async () => {
    setup({ conversationId: 'conv-areq-ledger' });
    fireEvent.click(await screen.findByTestId('home-conversation-settle'));
    const tree = screen.getByTestId('home-tree');
    await waitFor(() =>
      expect(
        tree
          .querySelector('[data-node="conversation"][data-id="conv-areq-ledger"]')
          ?.getAttribute('data-state'),
      ).toBe('settled'),
    );
  });
});
