/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import type { ChangesScope } from '../changes-api';

import { createBranchSessionFixture, createMockChangesApi } from '../../../stand-ins/changes';
import { ChangesSidebar } from '../ChangesSidebar';

const PROPOSED_A = 'agent-harbor:FM-AREQ901@areq/add-fm-areq901';

/** Selects `text` inside `el`, as a drag of the mouse would. */
function selectText(el: HTMLElement, text: string): void {
  const node = el.firstChild as Text;
  const start = node.data.indexOf(text);
  const range = document.createRange();
  range.setStart(node, start);
  range.setEnd(node, start + text.length);
  const selection = window.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
}

function renderManager(api = createMockChangesApi()) {
  render(() => <ChangesSidebar api={api} scope={{ kind: 'manager' }} pollMs={0} />);
  return api;
}

describe('ChangesSidebar', () => {
  afterEach(() => cleanup());

  it('shows the five tabs in order and opens on Requirements when a proposal needs approval', async () => {
    renderManager();
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    const tabs = screen.getAllByRole('tab').map(t => t.getAttribute('aria-label'));
    expect(tabs).toEqual(['Requirements', 'Specs', 'Implementation Details', 'Tests', 'Code']);
    expect(screen.getByRole('tab', { name: /Requirements/ }).getAttribute('aria-selected')).toBe(
      'true',
    );
    // No grouping dropdown in the tab bar: the tabs span its width.
    const tablist = screen.getByRole('tablist');
    expect(tablist.parentElement!.querySelector('select')).toBeNull();
    expect(tablist.className).toContain('w-full');
  });

  it('filters a category from the filter box under the tab bar; grouping is in its advanced panel', async () => {
    const api = createMockChangesApi();
    render(() => (
      <ChangesSidebar api={api} scope={{ kind: 'branch', sessionId: 'ux-changes' }} pollMs={0} />
    ));
    await screen.findByTestId('areqs-needs-approval');
    const sidebar = screen.getByTestId('changes-sidebar');
    const box = screen.getByTestId('changes-filter');
    // The tabs come first, the box under them (the operator, 2026-11-19).
    expect(
      screen.getByRole('tablist').compareDocumentPosition(box) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(within(sidebar).getAllByTestId(/^areq-card-/).length).toBeGreaterThan(1);
    fireEvent.input(screen.getByTestId('changes-filter-input'), {
      target: { value: 'three days' },
    });
    await waitFor(() =>
      expect(
        within(screen.getByTestId('areqs-needs-approval')).getAllByTestId(/^areq-card-/),
      ).toHaveLength(1),
    );
    // The same language as the left sidebar's: !status is the AREQ's stage, - excludes.
    fireEvent.input(screen.getByTestId('changes-filter-input'), {
      target: { value: '-!proposed' },
    });
    await waitFor(() =>
      expect(
        within(screen.getByTestId('areqs-needs-approval')).queryAllByTestId(/^areq-card-/),
      ).toHaveLength(0),
    );
    // The advanced panel edits the same terms: its Status control writes status:.
    fireEvent.click(screen.getByTestId('changes-filter-advanced-toggle'));
    fireEvent.change(screen.getByTestId('changes-filter-status'), {
      target: { value: 'proposed' },
    });
    expect((screen.getByTestId('changes-filter-input') as HTMLInputElement).value).toBe(
      'status:proposed -!proposed',
    );
    // Clear, from the advanced panel.
    fireEvent.click(screen.getByTestId('changes-filter-clear'));
    await waitFor(() =>
      expect(
        within(screen.getByTestId('areqs-needs-approval')).getAllByTestId(/^areq-card-/).length,
      ).toBeGreaterThan(1),
    );
  });

  it('keeps one filter per category: each tab has its own text', async () => {
    const api = createMockChangesApi();
    render(() => (
      <ChangesSidebar api={api} scope={{ kind: 'branch', sessionId: 'ux-changes' }} pollMs={0} />
    ));
    await screen.findByTestId('areqs-needs-approval');
    const input = () => screen.getByTestId('changes-filter-input') as HTMLInputElement;
    fireEvent.input(input(), { target: { value: 'three days' } });
    await waitFor(() => expect(input().value).toBe('three days'));
    fireEvent.click(screen.getByTestId('changes-tab-spec'));
    await waitFor(() => expect(input().value).toBe(''));
    fireEvent.click(screen.getByTestId('changes-tab-areqs'));
    await waitFor(() => expect(input().value).toBe('three days'));
  });

  it('lists every proposed AREQ under Needs your approval, from any scope', async () => {
    renderManager();
    const block = await screen.findByTestId('areqs-needs-approval');
    expect(within(block).getAllByTestId(/^areq-card-/)).toHaveLength(3);
    cleanup();
    const api = createMockChangesApi();
    render(() => (
      <ChangesSidebar api={api} scope={{ kind: 'branch', sessionId: 'ux-home' }} pollMs={0} />
    ));
    const block2 = await screen.findByTestId('areqs-needs-approval');
    expect(within(block2).getAllByTestId(/^areq-card-/)).toHaveLength(3);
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

  it('has no Reword button: the text is edited in place and Enter saves it (PATCH)', async () => {
    const api = renderManager();
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    expect(screen.queryByTestId('areq-reword-' + PROPOSED_A)).toBeNull();
    expect(screen.queryByText('Reword')).toBeNull();
    // compact first: a click on the excerpt expands it, a click on the text edits it
    fireEvent.click(screen.getByTestId('areq-excerpt-' + PROPOSED_A));
    fireEvent.click(screen.getByTestId('areq-text-' + PROPOSED_A));
    const editor = screen.getByTestId('areq-editor-' + PROPOSED_A) as HTMLTextAreaElement;
    editor.value = 'Reworded text.';
    fireEvent.keyDown(editor, { key: 'Enter' });
    await waitFor(() =>
      expect(api.state.areqs.find(a => a.key === PROPOSED_A)?.text).toBe('Reworded text.'),
    );
    await waitFor(() => expect(screen.queryByTestId('areq-editor-' + PROPOSED_A)).toBeNull());
    expect(screen.getByTestId('areq-card-' + PROPOSED_A).textContent).toContain('Reworded text.');
  });

  it('edits the title in place; leaving the field saves, Escape cancels', async () => {
    const api = renderManager();
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    const original = api.state.areqs.find(a => a.key === PROPOSED_A)?.title;
    fireEvent.click(screen.getByTestId('areq-title-' + PROPOSED_A));
    let input = screen.getByTestId('areq-title-editor-' + PROPOSED_A) as HTMLInputElement;
    input.value = 'Discarded';
    fireEvent.keyDown(input, { key: 'Escape' });
    expect(screen.queryByTestId('areq-title-editor-' + PROPOSED_A)).toBeNull();
    expect(api.state.areqs.find(a => a.key === PROPOSED_A)?.title).toBe(original);

    fireEvent.click(screen.getByTestId('areq-title-' + PROPOSED_A));
    input = screen.getByTestId('areq-title-editor-' + PROPOSED_A) as HTMLInputElement;
    input.value = 'A plan stuck on an approval is raised';
    input.focus(); // the window has focus: leaving the field for the page saves
    fireEvent.blur(input);
    await waitFor(() =>
      expect(api.state.areqs.find(a => a.key === PROPOSED_A)?.title).toBe(
        'A plan stuck on an approval is raised',
      ),
    );
  });

  it('does not edit an AREQ that is no longer proposed', async () => {
    renderManager();
    await screen.findByTestId('areqs-needs-approval');
    fireEvent.click(screen.getByTestId('areqs-undelivered-toggle'));
    fireEvent.click(screen.getByTestId('areq-title-agent-harbor:FM-AREQ41'));
    expect(screen.queryByTestId('areq-title-editor-agent-harbor:FM-AREQ41')).toBeNull();
    expect(screen.queryByTestId('areq-approve-agent-harbor:FM-AREQ41')).toBeNull();
  });

  it("shows a compact card: the text reflowed, not the spec file's hard line breaks", async () => {
    renderManager();
    const excerpt = await screen.findByTestId('areq-excerpt-' + PROPOSED_A);
    expect(excerpt.className).toContain('line-clamp-3');
    expect(excerpt.textContent).not.toContain('\n');
    expect(excerpt.textContent).toContain('more than three days is raised');
  });

  it('rejects with one click', async () => {
    const api = renderManager();
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    fireEvent.click(screen.getByTestId('areq-reject-' + PROPOSED_A));
    await waitFor(() => expect(screen.queryByTestId('areq-card-' + PROPOSED_A)).toBeNull());
    expect(api.state.areqs.find(a => a.key === PROPOSED_A)?.stage).toBe('rejected');
  });

  it('sends a comment on a selected range to the conversation the AREQ came from', async () => {
    const api = renderManager();
    const excerpt = await screen.findByTestId('areq-excerpt-' + PROPOSED_A);
    selectText(excerpt, 'more than three');
    fireEvent.mouseUp(excerpt);
    fireEvent.click(await screen.findByTestId('selection-comment-button'));
    const input = screen.getByTestId('selection-comment-input') as HTMLTextAreaElement;
    fireEvent.input(input, { target: { value: 'One working day is enough.' } });
    fireEvent.click(screen.getByTestId('selection-comment-send'));
    await waitFor(() => expect(api.state.sentToManager).toHaveLength(1));
    const sent = api.state.sentToManager![0]!;
    expect(sent.conversationId).toBe('conv-ledger');
    expect(sent.text).toContain(PROPOSED_A);
    expect(sent.text).toContain('> more than three');
    expect(sent.text).toContain('One working day is enough.');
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
    fireEvent.click(screen.getByRole('tab', { name: /^Specs/ }));
    expect(screen.getAllByTestId(/^scope-group-/).map(g => g.getAttribute('data-testid'))).toEqual([
      'scope-group-FM16',
    ]);
    fireEvent.click(screen.getByRole('tab', { name: /^Code/ }));
    fireEvent.click(screen.getByRole('tab', { name: /^Code/ }));
    fireEvent.click(screen.getByTestId('changes-filter-advanced-toggle'));
    fireEvent.click(screen.getByTestId('changes-grouping-commit'));
    await waitFor(() =>
      expect(
        screen.getAllByTestId(/^scope-group-/).map(g => g.getAttribute('data-testid')),
      ).toEqual(['scope-group-a1b2c3d4e5f6', 'scope-group-0f9e8d7c6b5a']),
    );
  });

  it("shows no Needs you strip: the feedback requests are the centre column's", async () => {
    renderManager();
    await screen.findByTestId('areqs-needs-approval');
    expect(screen.queryByTestId('needs-you-strip')).toBeNull();
    expect(screen.getByTestId('changes-sidebar').textContent).not.toContain(
      'Where should the AREQ record store live?',
    );
  });

  it('the AREQ card\'s Comment button sends the selection as Regarding "…", else about the whole AREQ', async () => {
    const api = renderManager();
    const excerpt = await screen.findByTestId('areq-excerpt-' + PROPOSED_A);
    expect(screen.queryByTestId('areq-conversation-' + PROPOSED_A)).toBeNull();
    selectText(excerpt, 'more than three');
    fireEvent.click(screen.getByTestId('areq-comment-' + PROPOSED_A));
    fireEvent.input(screen.getByTestId('areq-comment-input-' + PROPOSED_A), {
      target: { value: 'One working day is enough.' },
    });
    fireEvent.click(screen.getByTestId('areq-comment-send-' + PROPOSED_A));
    await waitFor(() => expect(api.state.sentToManager).toHaveLength(1));
    expect(api.state.sentToManager![0]).toEqual(
      expect.objectContaining({
        conversationId: 'conv-ledger',
        text: 'Regarding "more than three": One working day is enough.',
      }),
    );
    // With nothing selected: the whole AREQ.
    window.getSelection()!.removeAllRanges();
    await screen.findByTestId('areq-comment-sent-' + PROPOSED_A);
    await waitFor(
      () => expect(screen.queryByTestId('areq-comment-composer-' + PROPOSED_A)).toBeNull(),
      { timeout: 3000 },
    );
    fireEvent.click(screen.getByTestId('areq-comment-' + PROPOSED_A));
    fireEvent.input(screen.getByTestId('areq-comment-input-' + PROPOSED_A), {
      target: { value: 'Split it in two.' },
    });
    fireEvent.click(screen.getByTestId('areq-comment-send-' + PROPOSED_A));
    await waitFor(() => expect(api.state.sentToManager).toHaveLength(2));
    expect(api.state.sentToManager![1]!.text).toMatch(
      new RegExp(
        `^Regarding AREQ ${PROPOSED_A.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')} \\(".+"\\): Split it in two\\.$`,
      ),
    );
  });

  it("the Code tab renders each file with the task page's FileDiff and diff summary", async () => {
    const api = createMockChangesApi();
    render(() => (
      <ChangesSidebar api={api} scope={{ kind: 'branch', sessionId: 'ux-changes' }} pollMs={0} />
    ));
    await screen.findByTestId('areqs-needs-approval');
    fireEvent.click(screen.getByRole('tab', { name: /^Code/ }));
    const group = screen.getByTestId('scope-group-FM16');
    expect(within(group).getByTestId('task-diff-summary').textContent).toContain('4 files changed');
    expect(within(group).getAllByTestId('file-diff-path')).toHaveLength(4);
    await waitFor(() => expect(group.textContent).toContain("return ['areqs'"));
  });

  it('keeps an open inline editor and its draft across a poll', async () => {
    const api = createMockChangesApi();
    render(() => <ChangesSidebar api={api} scope={{ kind: 'manager' }} pollMs={25} />);
    await screen.findByTestId('areq-card-' + PROPOSED_A);
    fireEvent.click(screen.getByTestId('areq-excerpt-' + PROPOSED_A));
    fireEvent.click(screen.getByTestId('areq-text-' + PROPOSED_A));
    const before = screen.getByTestId('areq-editor-' + PROPOSED_A) as HTMLTextAreaElement;
    before.value = 'half-typed';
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

  describe('the categories a branch session shows (RS-AREQ5, RS-AREQ6, RS-AREQ9)', () => {
    function renderBranch(props: { codeView?: boolean; onOpenFile?: (path: string) => void } = {}) {
      const api = createMockChangesApi({
        fixture: createBranchSessionFixture({
          sessionId: 'sess-1',
          fileDiffs: { 'tests/auth.test.ts': '@@ -0,0 +1 @@\n+it()\n' },
        }),
      });
      render(() => (
        <ChangesSidebar
          api={api}
          scope={{ kind: 'branch', sessionId: 'sess-1' }}
          pollMs={0}
          {...(props.codeView
            ? { renderCode: () => <div data-testid="page-code-view">diff</div> }
            : {})}
          {...(props.onOpenFile ? { onOpenFile: props.onOpenFile } : {})}
        />
      ));
      return api;
    }

    it("Spec Changes: each spec file's summary with its AREQs, the wide-blast file marked", async () => {
      renderBranch();
      await screen.findByTestId('areqs-needs-approval');
      fireEvent.click(screen.getByTestId('changes-tab-spec'));
      const spec = await screen.findByTestId('spec-summary-M2-specs/OAuth2.md');
      expect(spec.textContent).toContain('refresh tokens rotate');
      expect(within(spec).getByTestId('spec-areq-AUTH-AREQ3').textContent).toContain('added');
    });

    it('Tests: Verification entries per milestone, failing first, the added ones marked', async () => {
      renderBranch();
      await screen.findByTestId('areqs-needs-approval');
      fireEvent.click(screen.getByTestId('changes-tab-tests'));
      const m2 = await screen.findByTestId('tests-milestone-M2');
      const entries = within(m2).getAllByTestId('verification-entry');
      expect(entries.map(e => e.getAttribute('data-status'))).toEqual([
        'failing',
        'pending',
        'pending',
        'passing',
      ]);
      expect(entries[0]!.textContent).toContain('added');
      expect(screen.getByTestId('tests-counts').textContent).toContain('1 failing');
      // The tab's count is the number of entries.
      expect(screen.getByTestId('changes-tab-tests').textContent).toMatch(/12$/);
    });

    it('Implementation Details: the text as written and the Key Source Files, which open', async () => {
      const opened: string[] = [];
      renderBranch({ onOpenFile: path => opened.push(path) });
      await screen.findByTestId('areqs-needs-approval');
      fireEvent.click(screen.getByTestId('changes-tab-implementation'));
      const m2 = await screen.findByTestId('implementation-milestone-M2');
      expect(m2.textContent).toContain('reuse detection');
      fireEvent.click(within(m2).getByText('src/config.ts'));
      expect(opened).toEqual(['src/config.ts']);
    });

    it("Code: the page's own diff view when it gives one", async () => {
      renderBranch({ codeView: true });
      await screen.findByTestId('areqs-needs-approval');
      fireEvent.click(screen.getByTestId('changes-tab-code'));
      expect(await screen.findByTestId('page-code-view')).toBeTruthy();
    });

    it('approving a proposal changes what the next read shows (stateful stand-in)', async () => {
      const api = renderBranch();
      const card = await screen.findByTestId(
        'areq-card-agent-harbor:OA-AREQ904@areq/add-oa-areq904',
      );
      fireEvent.click(within(card).getByRole('button', { name: /approve/i }));
      await waitFor(() =>
        expect(
          api.state.areqs.find(a => a.key === 'agent-harbor:OA-AREQ904@areq/add-oa-areq904')?.stage,
        ).toBe('approved'),
      );
      await waitFor(() =>
        expect(
          within(screen.getByTestId('areqs-needs-approval')).queryByTestId(
            'areq-card-agent-harbor:OA-AREQ904@areq/add-oa-areq904',
          ),
        ).toBeNull(),
      );
    });
  });
});
