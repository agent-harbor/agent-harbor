/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * specs/Specialized-Spec-Renderers.md, rendered: the Specs tab of a session
 * that produced a feature catalog opens it in the Feature Catalog renderer,
 * switches to the diff and the source, marks the session's changes, stages
 * priorities and sends them to the Manager as one turn; a milestones file
 * opens in the Milestones renderer; any other file in the plain view.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import {
  createFeatureCatalogSessionFixture,
  createMockChangesApi,
} from '../../../stand-ins/changes';
import { ChangesSidebar } from '../ChangesSidebar';
import {
  CATALOG_DIR,
  MILESTONES_PATH,
  OVERVIEW_PATH,
} from '../spec-renderers/fixtures/whiteboard-session';

function renderSession(props: Partial<Parameters<typeof ChangesSidebar>[0]> = {}) {
  const api = createMockChangesApi({
    fixture: createFeatureCatalogSessionFixture({ sessionId: 's1' }),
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

  it('stages priorities without moving rows, sorts on demand, and sends one turn to the Manager', async () => {
    const api = renderSession();
    await openCatalog();
    const badge = await screen.findByTestId('feature-priority-offline-mode');
    expect(badge.dataset['priority']).toBe('P7');
    fireEvent.keyDown(badge, { key: 'ArrowUp' });
    expect(screen.getByTestId('feature-priority-offline-mode').dataset['priority']).toBe('P5');
    // The row stays where it was until "Sort now".
    const lowGroup = screen.getByRole('region', { name: 'P7 Low' });
    expect(within(lowGroup).queryByTestId('feature-row-offline-mode')).not.toBeNull();
    fireEvent.click(screen.getByTestId('feature-catalog-sort-now'));
    expect(
      within(screen.getByRole('region', { name: 'P5 Medium' })).queryByTestId(
        'feature-row-offline-mode',
      ),
    ).not.toBeNull();
    // The picker: click the badge, choose P1.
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
    expect(screen.getByTestId('feature-catalog-staged').textContent).toContain(
      '2 priority changes',
    );
    fireEvent.click(screen.getByTestId('feature-catalog-send'));
    await waitFor(() => expect(api.state.sentToManager).toHaveLength(1));
    const turn = api.state.sentToManager![0]!;
    expect(turn.text).toContain(`Review of the feature catalog \`${CATALOG_DIR}/\``);
    expect(turn.text).toContain('`offline-mode` (Offline Mode): P7 → P5');
    expect(turn.text).toContain('`plugin-api` (Plugin API): P10 → P3');
    await waitFor(() => expect(screen.queryByTestId('feature-catalog-staged')).toBeNull());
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

  it('a row’s Comment and a criterion’s Comment are staged and sent with the priorities in one turn', async () => {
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
    // A priority too: one bar, one turn.
    fireEvent.keyDown(screen.getByTestId('feature-priority-export-formats'), { key: 'ArrowUp' });
    expect(screen.getByTestId('feature-catalog-staged').textContent).toContain(
      '1 priority change · 2 comments not sent',
    );
    fireEvent.click(screen.getByTestId('feature-catalog-send'));
    await waitFor(() => expect(api.state.sentToManager).toHaveLength(1));
    const text = api.state.sentToManager![0]!.text;
    expect(text).toContain('- `export-formats` (Export Formats): P7 → P5');
    expect(text).toContain(
      '- On `offline-mode` (Offline Mode): Is this needed for the first release?',
    );
    expect(text).toContain(
      '- On `real-time-collaboration` (Real-Time Collaboration), acceptance criterion "Two users see each other’s edits within 200 ms": Measured where?',
    );
    await waitFor(() => expect(screen.queryByTestId('feature-catalog-staged')).toBeNull());
  });

  it('a staged comment can be removed, and Discard drops comments with the priorities', async () => {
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
