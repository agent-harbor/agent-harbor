/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * specs/Specialized-Spec-Renderers.md, rendered: the Specs tab of a session
 * that produced a feature catalog opens it in the Feature Catalog renderer,
 * switches to the diff and the source, marks the session's changes, writes
 * priorities and statuses through the UI action service with their states on
 * the rows (specs/UI-Actions-On-Session-Files.md), and sends staged comments
 * to the Manager as one turn; a milestones file
 * opens in the Milestones renderer; any other file in the plain view.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import {
  createFeatureCatalogSessionFixture,
  createMockChangesApi,
  type MockChangesOptions,
} from '../../../stand-ins/changes';
import { ChangesSidebar } from '../ChangesSidebar';
import { CATALOG_DIR, MILESTONES_PATH, OVERVIEW_PATH } from '../../../stand-ins/whiteboard-session';

function renderSession(
  props: Partial<Parameters<typeof ChangesSidebar>[0]> = {},
  actions?: MockChangesOptions['actions'],
) {
  const api = createMockChangesApi({
    fixture: createFeatureCatalogSessionFixture({ sessionId: 's1' }),
    ...(actions !== undefined ? { actions } : {}),
  });
  render(() => (
    <ChangesSidebar
      api={api}
      scope={{ kind: 'branch', sessionId: 's1' }}
      pollMs={0}
      initialTab="spec"
      {...props}
    />
  ));
  return api;
}

async function openCatalog() {
  fireEvent.click(await screen.findByTestId(`spec-open-${CATALOG_DIR}`));
  return screen.findByTestId('feature-catalog');
}

describe('the Specs tab’s documents (SSR-AREQ2)', () => {
  afterEach(() => {
    cleanup();
    // The precision is kept per catalog in the browser (SSR-AREQ10).
    localStorage.clear();
  });

  it('one card per document, the catalog first with its kind', async () => {
    renderSession();
    const list = await screen.findByTestId('spec-summaries');
    const cards = within(list).getAllByRole('listitem');
    expect(cards.map(c => c.getAttribute('data-kind'))).toEqual([
      'milestones',
      'markdown',
      'feature-catalog',
    ]);
    // The cards are per group (M1: plan and overview; M2: the catalog).
    const catalog = screen.getByTestId(`spec-summary-M2-${CATALOG_DIR}`);
    expect(catalog.textContent).toContain('Feature catalog');
    expect(catalog.textContent).toContain('7 files changed: 3 added, 3 modified, 1 deleted');
  });
});

describe('the Feature Catalog renderer (SSR-AREQ9..SSR-AREQ13)', () => {
  afterEach(() => {
    cleanup();
    // The precision is kept per catalog in the browser (SSR-AREQ10).
    localStorage.clear();
  });

  it('opens the catalog with the session’s changes marked on the rows', async () => {
    renderSession();
    const catalog = await openCatalog();
    await waitFor(() =>
      expect(within(catalog).getAllByTestId(/^feature-row-(?!open-)/).length).toBe(14),
    );
    expect(screen.getByTestId('feature-catalog-changes').textContent).toContain(
      '3 added · 2 changed (2 re-prioritised) · 1 removed',
    );
    expect(screen.getByTestId('feature-row-comments-and-mentions').dataset['change']).toBe('added');
    expect(screen.getByTestId('feature-change-real-time-collaboration').textContent).toBe(
      'changed',
    );
    expect(screen.getByTestId('feature-change-export-formats').textContent).toBe('P3 → P7');
    expect(screen.getByTestId('feature-row-templates-gallery').dataset['change']).toBe('removed');
  });

  it('"Changes only" narrows to what the session changed', async () => {
    renderSession();
    const catalog = await openCatalog();
    await waitFor(() =>
      expect(within(catalog).getAllByTestId(/^feature-row-(?!open-)/).length).toBe(14),
    );
    fireEvent.click(screen.getByTestId('feature-catalog-changes-only'));
    expect(within(catalog).getAllByTestId(/^feature-row-(?!open-)/).length).toBe(6);
  });

  it('a row opens its detail with the field-level changes', async () => {
    renderSession();
    await openCatalog();
    fireEvent.click(await screen.findByTestId('feature-row-open-real-time-collaboration'));
    const detail = await screen.findByTestId('feature-detail');
    expect(within(detail).getByTestId('feature-field-change-priority').textContent).toContain(
      'P5 → P2',
    );
    expect(within(detail).getByTestId('feature-field-change-dependsOn').textContent).toContain(
      '+websocket-infrastructure',
    );
    expect(
      within(detail).getByTestId('feature-field-change-acceptanceCriteria').textContent,
    ).toContain('+2');
    // A priority inversion: P2 depends on websocket-infrastructure at P3.
    expect(detail.textContent).toContain('Depends on lower-priority WebSocket Infrastructure');
  });

  it('the precision setting switches the groups between five and ten levels', async () => {
    renderSession();
    const catalog = await openCatalog();
    await waitFor(() =>
      expect(within(catalog).getAllByTestId(/^feature-row-(?!open-)/).length).toBe(14),
    );
    const groups = () =>
      within(screen.getByTestId('feature-catalog-list'))
        .getAllByRole('region')
        .map(r => r.getAttribute('aria-label'));
    expect(groups()[0]).toBe('P1 Critical');
    fireEvent.click(screen.getByTestId('feature-catalog-precision-fine'));
    expect(groups()).toContain('P2 Critical');
    expect(groups()).toContain('P4 High');
  });

  it('writes a priority at once, without moving rows; sorts on demand; the agent is told', async () => {
    const api = renderSession();
    await openCatalog();
    const badge = await screen.findByTestId('feature-priority-offline-mode');
    expect(badge.dataset['priority']).toBe('P7');
    fireEvent.keyDown(badge, { key: 'ArrowUp' });
    expect(screen.getByTestId('feature-priority-offline-mode').dataset['priority']).toBe('P5');
    await waitFor(() =>
      expect(screen.getByTestId('feature-edit-offline-mode-priority').dataset['state']).toBe(
        'saved',
      ),
    );
    expect(screen.getByTestId('feature-edit-offline-mode-priority').textContent).toContain(
      'was P7 · saved',
    );
    // Written by the holder as a structural edit; the agent gets one operator.edited line.
    expect(api.state.files!['s1']![`${CATALOG_DIR}/offline-mode.org`]).toContain(':priority: P5');
    expect(api.actions!.notifications).toEqual([
      `the operator edited ${CATALOG_DIR}/offline-mode.org: offline-mode :priority: P7 → P5`,
    ]);
    const sent = api.actions!.log[0]!.request;
    expect(sent.action).toMatchObject({ kind: 'feature.set', from: 'P7', to: 'P5' });
    expect(sent.baseVersion).toMatch(/^sha256:[0-9a-f]{64}$/);
    // The row stays where it was until "Sort now".
    const lowGroup = screen.getByRole('region', { name: 'P7 Low' });
    expect(within(lowGroup).queryByTestId('feature-row-offline-mode')).not.toBeNull();
    fireEvent.click(screen.getByTestId('feature-catalog-sort-now'));
    expect(
      within(screen.getByRole('region', { name: 'P5 Medium' })).queryByTestId(
        'feature-row-offline-mode',
      ),
    ).not.toBeNull();
    // Nothing waits to be sent: no bar, no turn.
    expect(screen.queryByTestId('feature-catalog-staged')).toBeNull();
    expect(api.state.sentToManager).toHaveLength(0);
  });

  it('the picker writes too, and the next edit of the file carries the version the last one returned', async () => {
    const api = renderSession();
    await openCatalog();
    fireEvent.pointerDown(screen.getByTestId('feature-priority-plugin-api'), {
      button: 0,
      clientY: 10,
    });
    fireEvent.pointerUp(screen.getByTestId('feature-priority-plugin-api'), { clientY: 10 });
    fireEvent.click(
      within(await screen.findByTestId('feature-priority-picker-plugin-api')).getByTestId(
        'feature-priority-option-P3',
      ),
    );
    fireEvent.keyDown(screen.getByTestId('feature-priority-plugin-api'), { key: 'ArrowUp' });
    await waitFor(() => expect(api.actions!.log).toHaveLength(2));
    const [first, second] = api.actions!.log;
    expect(first!.request.action).toMatchObject({ from: 'P10', to: 'P3' });
    expect(second!.request.action).toMatchObject({ from: 'P3', to: 'P1' });
    expect(first!.outcome.state).toBe('applied');
    expect(second!.request.baseVersion).toBe(
      first!.outcome.state === 'applied' ? first!.outcome.version : undefined,
    );
    expect(second!.outcome).toMatchObject({ state: 'applied', rebased: false });
    expect(api.state.files!['s1']![`${CATALOG_DIR}/plugin-api.org`]).toContain(':priority: P1');
  });

  it('a field the agent changed meanwhile is a conflict: the file’s value, then Re-apply', async () => {
    const api = renderSession({}, { agentEdits: { 'export-formats': { priority: 'P4' } } });
    await openCatalog();
    fireEvent.keyDown(await screen.findByTestId('feature-priority-export-formats'), {
      key: 'ArrowUp',
    });
    const note = () => screen.getByTestId('feature-edit-export-formats-priority');
    await waitFor(() => expect(note().dataset['state']).toBe('conflict'));
    expect(note().textContent).toContain('you set P5; the file now has P4');
    expect(screen.getByTestId('feature-priority-export-formats').dataset['priority']).toBe('P4');
    expect(api.state.files!['s1']![`${CATALOG_DIR}/export-formats.org`]).toContain(':priority: P4');
    fireEvent.click(screen.getByTestId('feature-edit-export-formats-priority-reapply'));
    await waitFor(() => expect(note().dataset['state']).toBe('saved'));
    expect(api.state.files!['s1']![`${CATALOG_DIR}/export-formats.org`]).toContain(':priority: P5');
    // Re-apply is a new intent against the file's value, with its own key.
    const [first, again] = api.actions!.log;
    expect(again!.request.action).toMatchObject({ from: 'P4', to: 'P5' });
    expect(again!.request.idempotencyKey).not.toBe(first!.request.idempotencyKey);
  });

  it('a conflict’s Keep leaves the file’s value', async () => {
    renderSession({}, { agentEdits: { 'export-formats': { priority: 'P4' } } });
    await openCatalog();
    fireEvent.keyDown(await screen.findByTestId('feature-priority-export-formats'), {
      key: 'ArrowUp',
    });
    fireEvent.click(await screen.findByTestId('feature-edit-export-formats-priority-keep'));
    expect(screen.queryByTestId('feature-edit-export-formats-priority')).toBeNull();
    expect(screen.getByTestId('feature-priority-export-formats').dataset['priority']).toBe('P7');
  });

  it('the agent’s change of another field is applied on top (a rebase, not a conflict)', async () => {
    const api = renderSession({}, { agentEdits: { 'offline-mode': { status: 'approved' } } });
    await openCatalog();
    fireEvent.keyDown(await screen.findByTestId('feature-priority-offline-mode'), {
      key: 'ArrowUp',
    });
    await waitFor(() =>
      expect(screen.getByTestId('feature-edit-offline-mode-priority').dataset['state']).toBe(
        'saved',
      ),
    );
    expect(api.actions!.log[0]!.outcome).toMatchObject({ state: 'applied', rebased: true });
    const file = api.state.files!['s1']![`${CATALOG_DIR}/offline-mode.org`]!;
    expect(file).toContain(':priority: P5');
    expect(file).toContain(':status: approved');
  });

  it('an unreachable executor changes nothing; Retry sends the same intent with its key', async () => {
    const api = renderSession({}, { unreachable: 1 });
    await openCatalog();
    fireEvent.keyDown(await screen.findByTestId('feature-priority-offline-mode'), {
      key: 'ArrowUp',
    });
    const note = () => screen.getByTestId('feature-edit-offline-mode-priority');
    await waitFor(() => expect(note().dataset['state']).toBe('not_saved'));
    expect(note().textContent).toContain('P5 not saved');
    expect(note().textContent).toContain('cannot be reached');
    // The badge shows what the file holds: nothing was written, nothing queued.
    expect(screen.getByTestId('feature-priority-offline-mode').dataset['priority']).toBe('P7');
    expect(api.state.files!['s1']![`${CATALOG_DIR}/offline-mode.org`]).toContain(':priority: P7');
    expect(api.actions!.notifications).toHaveLength(0);
    fireEvent.click(screen.getByTestId('feature-edit-offline-mode-priority-retry'));
    await waitFor(() => expect(note().dataset['state']).toBe('saved'));
    const [first, retry] = api.actions!.log;
    expect(retry!.request.idempotencyKey).toBe(first!.request.idempotencyKey);
    expect(api.state.files!['s1']![`${CATALOG_DIR}/offline-mode.org`]).toContain(':priority: P5');
  });

  it('an unanswered action is not saved as far as the row knows; Retry answers from the holder’s record', async () => {
    const api = renderSession({}, { unanswered: 1 });
    await openCatalog();
    fireEvent.keyDown(await screen.findByTestId('feature-priority-offline-mode'), {
      key: 'ArrowUp',
    });
    const note = () => screen.getByTestId('feature-edit-offline-mode-priority');
    await waitFor(() => expect(note().dataset['state']).toBe('not_saved'));
    expect(note().textContent).toContain('Retrying is safe');
    fireEvent.click(screen.getByTestId('feature-edit-offline-mode-priority-retry'));
    await waitFor(() => expect(note().dataset['state']).toBe('saved'));
    // Applied once: the replay wrote nothing again and told the agent nothing again.
    expect(api.actions!.notifications).toHaveLength(1);
  });

  it('the detail’s status menu writes the status', async () => {
    const api = renderSession();
    await openCatalog();
    fireEvent.click(await screen.findByTestId('feature-row-open-offline-mode'));
    const menu = (await screen.findByTestId('feature-status-offline-mode')) as HTMLSelectElement;
    fireEvent.change(menu, { target: { value: 'approved' } });
    await waitFor(() =>
      expect(screen.getAllByTestId('feature-edit-offline-mode-status')[0]!.dataset['state']).toBe(
        'saved',
      ),
    );
    expect(api.state.files!['s1']![`${CATALOG_DIR}/offline-mode.org`]).toContain(
      ':status: approved',
    );
  });

  it('without the action service, priorities are read-only', async () => {
    const api = renderSession({}, false);
    await openCatalog();
    fireEvent.keyDown(await screen.findByTestId('feature-priority-offline-mode'), {
      key: 'ArrowUp',
    });
    expect(screen.getByTestId('feature-priority-offline-mode').dataset['priority']).toBe('P7');
    expect(screen.queryByTestId('feature-edit-offline-mode-priority')).toBeNull();
    expect(api.actions).toBeUndefined();
  });

  it('the graph and the milestone views, the latter flagging a dependency planned later', async () => {
    renderSession();
    await openCatalog();
    fireEvent.click(await screen.findByTestId('feature-catalog-view-graph'));
    const graph = await screen.findByTestId('feature-catalog-graph');
    expect(within(graph).getByTestId('feature-node-canvas-engine').dataset['layer']).toBe('0');
    expect(within(graph).getByTestId('feature-node-comments-and-mentions').dataset['layer']).toBe(
      '3',
    );
    fireEvent.click(screen.getByTestId('feature-catalog-view-milestones'));
    expect(
      await screen.findByTestId('feature-late-dep-version-history-real-time-collaboration'),
    ).toBeTruthy();
    expect(screen.getByTestId('feature-milestone-none').textContent).toContain('Offline Mode');
  });

  it('switches to the Diff and the Source views; a feature’s Source opens its file', async () => {
    renderSession();
    await openCatalog();
    fireEvent.click(screen.getByTestId('spec-document-mode-diff'));
    expect(await screen.findByTestId('spec-document-diff')).toBeTruthy();
    fireEvent.click(screen.getByTestId('spec-document-mode-rendered'));
    fireEvent.click(await screen.findByTestId('feature-row-open-canvas-engine'));
    fireEvent.click(await screen.findByTestId('feature-open-source'));
    const source = await screen.findByTestId('spec-document-source-text');
    expect(source.dataset['path']).toBe(`${CATALOG_DIR}/canvas-engine.org`);
    expect(source.textContent).toContain('#+TITLE: Canvas Rendering Engine');
    fireEvent.click(screen.getByTestId('spec-document-back'));
    expect(await screen.findByTestId('spec-summaries')).toBeTruthy();
  });

  it('the sidebar filter narrows the features', async () => {
    renderSession({ initialSpecDocument: { key: CATALOG_DIR }, initialFilter: 'collaboration' });
    const catalog = await screen.findByTestId('feature-catalog');
    await waitFor(() =>
      expect(
        within(catalog)
          .getAllByTestId(/^feature-row-(?!open-)/)
          .map(r => r.getAttribute('data-testid')),
      ).toEqual(['feature-row-real-time-collaboration']),
    );
  });
});

describe('comments on features (SSR-AREQ16)', () => {
  afterEach(() => {
    cleanup();
    localStorage.clear();
  });

  it('a row’s Comment and a criterion’s Comment are staged and sent in one turn; priorities are not in it', async () => {
    const api = renderSession();
    await openCatalog();
    // From the list: the row's comment button, without opening the feature.
    fireEvent.click(await screen.findByTestId('feature-comment-offline-mode'));
    fireEvent.input(await screen.findByTestId('feature-comment-input-offline-mode'), {
      target: { value: 'Is this needed for the first release?' },
    });
    fireEvent.click(screen.getByTestId('feature-comment-send-offline-mode'));
    expect(screen.queryByTestId('feature-comment-composer-offline-mode')).toBeNull();
    expect(screen.getByTestId('feature-comment-offline-mode').textContent).toContain('1');
    // From the detail: one acceptance criterion.
    fireEvent.click(screen.getByTestId('feature-row-open-real-time-collaboration'));
    fireEvent.click(
      await screen.findByTestId('feature-criterion-comment-real-time-collaboration-0'),
    );
    fireEvent.input(await screen.findByTestId('feature-comment-input-real-time-collaboration'), {
      target: { value: 'Measured where?' },
    });
    fireEvent.click(screen.getByTestId('feature-comment-send-real-time-collaboration'));
    expect(screen.getByTestId('feature-staged-comments').textContent).toContain('Measured where?');
    // A priority is written, not staged: the bar counts the comments only (UIA-AREQ9).
    fireEvent.keyDown(screen.getByTestId('feature-priority-export-formats'), { key: 'ArrowUp' });
    expect(screen.getByTestId('feature-catalog-staged').textContent).toContain(
      '2 comments not sent',
    );
    fireEvent.click(screen.getByTestId('feature-catalog-send'));
    await waitFor(() => expect(api.state.sentToManager).toHaveLength(1));
    const text = api.state.sentToManager![0]!.text;
    expect(text).not.toContain('P7 → P5');
    expect(text).toContain(
      '- On `offline-mode` (Offline Mode): Is this needed for the first release?',
    );
    expect(text).toContain(
      '- On `real-time-collaboration` (Real-Time Collaboration), acceptance criterion "Two users see each other’s edits within 200 ms": Measured where?',
    );
    await waitFor(() => expect(screen.queryByTestId('feature-catalog-staged')).toBeNull());
  });

  it('a staged comment can be removed, and Discard drops the comments', async () => {
    renderSession();
    await openCatalog();
    fireEvent.click(await screen.findByTestId('feature-row-open-canvas-engine'));
    fireEvent.click(await screen.findByTestId('feature-detail-comment'));
    fireEvent.input(await screen.findByTestId('feature-comment-input-canvas-engine'), {
      target: { value: 'WebGPU instead?' },
    });
    fireEvent.click(screen.getByTestId('feature-comment-send-canvas-engine'));
    const staged = screen.getByTestId('feature-staged-comments');
    fireEvent.click(within(staged).getByRole('button', { name: 'Remove the comment' }));
    expect(screen.queryByTestId('feature-catalog-staged')).toBeNull();
    fireEvent.click(screen.getByTestId('feature-detail-comment'));
    fireEvent.input(await screen.findByTestId('feature-comment-input-canvas-engine'), {
      target: { value: 'Again' },
    });
    fireEvent.click(screen.getByTestId('feature-comment-send-canvas-engine'));
    fireEvent.click(screen.getByTestId('feature-catalog-discard'));
    expect(screen.queryByTestId('feature-staged-comments')).toBeNull();
  });

  it('list rows carry no left rule: the change is the chip', async () => {
    renderSession();
    await openCatalog();
    const row = await screen.findByTestId('feature-row-comments-and-mentions');
    expect(row.className).not.toMatch(/border-l/);
    expect(screen.getByTestId('feature-change-comments-and-mentions').textContent).toBe('new');
  });
});

describe('the Milestones renderer and the plain view (SSR-AREQ14, SSR-AREQ3)', () => {
  afterEach(() => {
    cleanup();
    // The precision is kept per catalog in the browser (SSR-AREQ10).
    localStorage.clear();
  });

  it('a milestones file renders as the milestone timeline with its changes marked', async () => {
    renderSession({ initialSpecDocument: { key: MILESTONES_PATH } });
    const view = await screen.findByTestId('milestones-renderer');
    expect(within(view).getByTestId('milestone-change-M4').textContent).toBe('new');
    expect(within(view).getByTestId('milestone-change-M1').textContent).toBe('changed');
    expect(view.textContent).toContain('in progress → completed');
    expect(view.textContent).toContain('Start the shape tools');
  });

  it('a Markdown spec renders in the plain view', async () => {
    renderSession({ initialSpecDocument: { key: OVERVIEW_PATH } });
    const plain = await screen.findByTestId('spec-plain-view');
    expect(plain.textContent).toContain('Scope of the first release');
    expect(screen.getByTestId('spec-document-mode-rendered').textContent).toBe('Rendered');
  });
});
