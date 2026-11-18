/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import type { ChangesScope } from '../changes-api';

import { createMockChangesApi } from '../changes-mock';
import { ChangesSidebar } from '../ChangesSidebar';

const PROPOSED_A = 'proposal:operator-notified-on-stuck-plans';

function renderManager(api = createMockChangesApi()) {
  render(() => <ChangesSidebar api={api} scope={{ kind: 'manager' }} pollMs={0} />);
  return api;
}

describe('ChangesSidebar', () => {
  afterEach(() => cleanup());

  it('shows the five tabs in order and opens on AREQs when a proposal needs approval', async () => {
    renderManager();
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    const tabs = screen.getAllByRole('tab').map(t => t.textContent?.replace(/\d+$/, '').trim());
    expect(tabs).toEqual(['AREQs', 'Spec Changes', 'Tests', 'Implementation Details', 'Code']);
    expect(screen.getByRole('tab', { name: /AREQs/ }).getAttribute('aria-selected')).toBe('true');
  });

  it('lists every proposed AREQ under Needs your approval, from any scope', async () => {
    renderManager();
    const block = await screen.findByTestId('areqs-needs-approval');
    expect(within(block).getAllByTestId(/^areq-card-/)).toHaveLength(2);
    cleanup();
    const api = createMockChangesApi();
    render(() => (
      <ChangesSidebar api={api} scope={{ kind: 'branch', sessionId: 'ux-home' }} pollMs={0} />
    ));
    const block2 = await screen.findByTestId('areqs-needs-approval');
    expect(within(block2).getAllByTestId(/^areq-card-/)).toHaveLength(2);
  });

  it('approves with one click: the card leaves the approval block and joins the undelivered inventory', async () => {
    const api = renderManager();
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    fireEvent.click(screen.getByTestId('areq-approve-' + PROPOSED_A));
    await waitFor(() => expect(screen.queryByTestId('areq-card-' + PROPOSED_A)).toBeNull());
    expect(api.state.areqs.find(a => a.key === PROPOSED_A)?.stage).toBe('approved');
    // the inventory is collapsed by default; expand it
    fireEvent.click(screen.getByTestId('areqs-undelivered-toggle'));
    const inv = screen.getByTestId('areqs-undelivered');
    expect(within(inv).getByText(/operator notified|waiting on an approval/i)).toBeTruthy();
  });

  it('rewords in place and saves on confirm', async () => {
    const api = renderManager();
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    fireEvent.click(screen.getByTestId('areq-reword-' + PROPOSED_A));
    const editor = screen.getByTestId('areq-editor-' + PROPOSED_A) as HTMLTextAreaElement;
    fireEvent.input(editor, { target: { value: 'Reworded text.' } });
    fireEvent.click(screen.getByTestId('areq-save-' + PROPOSED_A));
    await waitFor(() =>
      expect(api.state.areqs.find(a => a.key === PROPOSED_A)?.text).toBe('Reworded text.'),
    );
    await waitFor(() => expect(screen.queryByTestId('areq-editor-' + PROPOSED_A)).toBeNull());
    expect(screen.getByTestId('areq-card-' + PROPOSED_A).textContent).toContain('Reworded text.');
  });

  it('rejects with an optional reason', async () => {
    const api = renderManager();
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    fireEvent.click(screen.getByTestId('areq-reject-' + PROPOSED_A));
    fireEvent.input(screen.getByTestId('areq-reject-reason-' + PROPOSED_A), {
      target: { value: 'duplicate' },
    });
    fireEvent.click(screen.getByTestId('areq-reject-confirm-' + PROPOSED_A));
    await waitFor(() => expect(screen.queryByTestId('areq-card-' + PROPOSED_A)).toBeNull());
    const rejected = api.state.areqs.find(a => a.key === PROPOSED_A);
    expect([rejected?.stage, rejected?.rejection?.reason]).toEqual(['rejected', 'duplicate']);
  });

  it('undelivered inventory shows stage, initiative, milestones, sessions, age and stuck', async () => {
    renderManager();
    await screen.findByTestId('areqs-needs-approval');
    fireEvent.click(screen.getByTestId('areqs-undelivered-toggle'));
    const card = screen.getByTestId('areq-card-agent-harbor:FM-AREQ44');
    expect(card.textContent).toContain('Manager UX');
    expect(card.textContent).toContain('FM16');
    expect(card.textContent).toContain('ux-changes');
    expect(card.textContent).toContain('4d');
    expect(within(card).getByTestId('areq-stuck-agent-harbor:FM-AREQ44')).toBeTruthy();
    expect(screen.queryByTestId('areq-card-agent-harbor:FM-AREQ10')).toBeNull(); // shipped is not undelivered
  });

  it('manager scope groups the Code tab by every active branch, with its stage', async () => {
    renderManager();
    await screen.findByTestId('areqs-needs-approval');
    fireEvent.click(screen.getByRole('tab', { name: /^Code/ }));
    const groups = screen.getAllByTestId(/^scope-group-/).map(g => g.getAttribute('data-testid'));
    expect(groups).toEqual([
      'scope-group-ux-changes',
      'scope-group-ux-home',
      'scope-group-ux-ledger',
    ]);
    expect(screen.getByTestId('scope-group-ux-ledger').textContent).toContain('landing');
  });

  it('branch scope groups per milestone by default and per commit via the grouping control', async () => {
    const api = createMockChangesApi();
    render(() => (
      <ChangesSidebar api={api} scope={{ kind: 'branch', sessionId: 'ux-changes' }} pollMs={0} />
    ));
    await screen.findByTestId('areqs-needs-approval');
    fireEvent.click(screen.getByRole('tab', { name: /Spec Changes/ }));
    expect(screen.getAllByTestId(/^scope-group-/).map(g => g.getAttribute('data-testid'))).toEqual([
      'scope-group-FM16',
    ]);
    fireEvent.click(screen.getByRole('tab', { name: /^Code/ }));
    fireEvent.click(screen.getByRole('tab', { name: /^Code/ }));
    fireEvent.change(screen.getByTestId('changes-grouping'), { target: { value: 'commit' } });
    await waitFor(() =>
      expect(
        screen.getAllByTestId(/^scope-group-/).map(g => g.getAttribute('data-testid')),
      ).toEqual(['scope-group-a1b2c3d4e5f6', 'scope-group-0f9e8d7c6b5a']),
    );
  });

  it('shows the Needs you strip with the open feedback requests', async () => {
    renderManager();
    const strip = await screen.findByTestId('needs-you-strip');
    expect(strip.textContent).toContain('Where should the AREQ record store live?');
  });

  it('the Code tab shows the patch of a changed file', async () => {
    const api = createMockChangesApi();
    render(() => (
      <ChangesSidebar api={api} scope={{ kind: 'branch', sessionId: 'ux-changes' }} pollMs={0} />
    ));
    await screen.findByTestId('areqs-needs-approval');
    fireEvent.click(screen.getByRole('tab', { name: /^Code/ }));
    expect(screen.getByText(/return \['areqs'/)).toBeTruthy();
  });

  it('keeps an open Reword editor and its draft across a poll', async () => {
    const api = createMockChangesApi();
    render(() => <ChangesSidebar api={api} scope={{ kind: 'manager' }} pollMs={25} />);
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    fireEvent.click(screen.getByTestId('areq-reword-' + PROPOSED_A));
    fireEvent.input(screen.getByTestId('areq-editor-' + PROPOSED_A), {
      target: { value: 'half-typed' },
    });
    await new Promise(resolve => setTimeout(resolve, 200)); // several polls
    const editor = screen.getByTestId('areq-editor-' + PROPOSED_A) as HTMLTextAreaElement;
    expect(editor.value).toBe('half-typed');
  });

  it('shows the new scope at once when the scope changes, never the previous one', async () => {
    const api = createMockChangesApi();
    const [scope, setScope] = createSignal<ChangesScope>({
      kind: 'branch',
      sessionId: 'ux-changes',
    });
    render(() => <ChangesSidebar api={api} scope={scope()} pollMs={0} />);
    await screen.findByTestId('areqs-needs-approval');
    fireEvent.click(screen.getByRole('tab', { name: /^Code/ }));
    expect(screen.queryByTestId('scope-group-FM16')).not.toBeNull();
    setScope({ kind: 'manager' });
    // the new scope reopens on what needs the operator (RS-AREQ13), not on the old tab
    await screen.findByTestId('areqs-needs-approval');
    fireEvent.click(screen.getByRole('tab', { name: /^Code/ }));
    await waitFor(() =>
      expect(
        screen.getAllByTestId(/^scope-group-/).map(g => g.getAttribute('data-testid')),
      ).toEqual(['scope-group-ux-changes', 'scope-group-ux-home', 'scope-group-ux-ledger']),
    );
  });

  it('ignores a slow refresh that was started before a newer one finished', async () => {
    const base = createMockChangesApi();
    let calls = 0;
    const api = {
      ...base,
      // The first read answers late with the old (still proposed) state.
      listAreqs: async () => {
        const snapshot = await base.listAreqs();
        if (++calls === 1) await new Promise(resolve => setTimeout(resolve, 150));
        return snapshot;
      },
    };
    // t=0 refresh #1 starts (answers at ~150 with the old state); t=20 the operator approves;
    // t=100 poll #2 answers at once with the approved state; at t=170 #1's stale answer has landed.
    render(() => <ChangesSidebar api={api} scope={{ kind: 'manager' }} pollMs={100} />);
    await new Promise(resolve => setTimeout(resolve, 20));
    await base.approveAreq(PROPOSED_A);
    await new Promise(resolve => setTimeout(resolve, 150));
    expect(screen.queryByTestId('areq-card-' + PROPOSED_A)).toBeNull();
  });
});
