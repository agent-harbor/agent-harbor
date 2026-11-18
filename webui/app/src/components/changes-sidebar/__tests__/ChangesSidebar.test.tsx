/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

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
    expect(api.state.areqs.find(a => a.id === PROPOSED_A)?.stage).toBe('approved');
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
      expect(api.state.areqs.find(a => a.id === PROPOSED_A)?.text).toBe('Reworded text.'),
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
    const rejected = api.state.areqs.find(a => a.id === PROPOSED_A);
    expect([rejected?.stage, rejected?.reject_reason]).toEqual(['rejected', 'duplicate']);
  });

  it('undelivered inventory shows stage, initiative, milestones, sessions, age and stuck', async () => {
    renderManager();
    await screen.findByTestId('areqs-needs-approval');
    fireEvent.click(screen.getByTestId('areqs-undelivered-toggle'));
    const card = screen.getByTestId('areq-card-FM-AREQ44');
    expect(card.textContent).toContain('Manager UX');
    expect(card.textContent).toContain('FM16');
    expect(card.textContent).toContain('ux-changes');
    expect(card.textContent).toContain('4d');
    expect(within(card).getByTestId('areq-stuck-FM-AREQ44')).toBeTruthy();
    expect(screen.queryByTestId('areq-card-FM-AREQ10')).toBeNull(); // shipped is not undelivered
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
});
