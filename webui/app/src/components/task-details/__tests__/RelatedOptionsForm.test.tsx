/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Related options in the question form (specs/Agent-Feedback.md § "Related
 * options"): an unavailable option stays focusable with its reason and a
 * **Choose …** link; a cleared choice shows "Cleared: needs …" with Undo; a
 * follow-up question appears one level deep; two questions are a matrix when
 * it fits and the window is at least 600 px wide; and Submit sends
 * `{ answers }`.
 *
 * The one stand-in is the layout width: jsdom lays nothing out, so every box
 * measures 0 px. The matrix tests give the form a width by stubbing
 * `getBoundingClientRect` and set the window's width, which is exactly the
 * input the "drawn only when it fits" rule reads; everything else is the real
 * component over the real rules.
 *
 * The description links run the page's real terminal-link resolver; only its
 * network lookups (`resolve-path`, file metadata, the session list) are
 * injected functions answering from a two-file workspace, because the test
 * has no server and these calls are the resolver's documented seam
 * (TerminalLinkResolverDeps).
 */

import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { FeedbackResponseItem } from '@agent-harbor/rest-client';

import { relatedOptionsExample } from '../../../stories/fixtures/feedback';
import { linkDescription } from '../../../lib/description-links';
import { TerminalLinkResolver } from '../../../lib/terminal-smart-links';
import { FeedbackResponse } from '../FeedbackResponse';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function renderRequest(item: FeedbackResponseItem) {
  const onRespond = vi.fn();
  render(() => (
    <FeedbackResponse
      feedbackId={item.id}
      taskId={item.taskId}
      feedbackType={item.type}
      question={item.question}
      questions={item.questions!}
      onRespond={onRespond}
    />
  ));
  return { onRespond };
}

/** Give every box `width` px and the window `windowWidth` px. */
function layout(width: number, windowWidth: number) {
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
    width,
    height: 100,
    top: 0,
    left: 0,
    right: width,
    bottom: 100,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  } as DOMRect);
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: windowWidth });
}

const tree = () => relatedOptionsExample('tree', 'session-1');
const matrix = () => relatedOptionsExample('matrix', 'session-1');
const radio = (name: string) => screen.getByRole('radio', { name }) as HTMLInputElement;

describe('a tree of related questions', () => {
  it('marks an option whose requirement is unmet unavailable but focusable, with its reason', () => {
    renderRequest(tree());
    // Store opens once Scope is answered; "On the hub" then needs the other Scope.
    fireEvent.click(radio('Per run'));
    const hub = radio('On the hub');
    expect(hub.getAttribute('aria-disabled')).toBe('true');
    expect(hub.disabled).toBe(false);
    hub.focus();
    expect(document.activeElement).toBe(hub);
    const option = hub.closest('[data-testid="related-option"]') as HTMLElement;
    expect(within(option).getByTestId('related-option-reason').textContent).toContain(
      'needs Scope: Fleet-wide',
    );
    // Choosing it does nothing.
    fireEvent.click(hub);
    expect(hub.checked).toBe(false);
  });

  it('keeps the previous choice when the arrow keys land on an unavailable radio', () => {
    renderRequest(tree());
    fireEvent.click(radio('Per run'));
    const runSpec = radio('In the RunSpec');
    fireEvent.click(runSpec);
    runSpec.focus();
    // A native radio group answers an arrow key by focusing the next radio and
    // clicking it (https://html.spec.whatwg.org/multipage/input.html#radio-button-state-(type=radio)).
    // jsdom does not, so the test takes both steps the browser takes.
    fireEvent.keyDown(runSpec, { key: 'ArrowDown' });
    const hub = radio('On the hub');
    hub.focus();
    fireEvent.click(hub);
    expect(document.activeElement).toBe(hub);
    expect(hub.checked).toBe(false);
    expect(radio('In the RunSpec').checked).toBe(true);
    // The reason is announced with the focused radio.
    const reason = document.getElementById(hub.getAttribute('aria-describedby')!);
    expect(reason?.textContent).toContain('needs Scope: Fleet-wide');
  });

  it('makes the required choice from the Choose link', () => {
    renderRequest(tree());
    fireEvent.click(radio('Per run'));
    fireEvent.click(screen.getByRole('button', { name: 'Choose Scope: Fleet-wide' }));
    expect(radio('Fleet-wide').checked).toBe(true);
    expect(radio('On the hub').getAttribute('aria-disabled')).toBeNull();
  });

  it('reveals a follow-up question one level deep', () => {
    renderRequest(tree());
    const headers = () =>
      screen.getAllByTestId('related-question').map(el => el.getAttribute('data-header'));
    // Store has no option available until Scope is answered.
    expect(headers()).toEqual(['Scope']);
    fireEvent.click(radio('Fleet-wide'));
    expect(headers()).toEqual(['Scope', 'Store']);
    fireEvent.click(radio('On the hub'));
    expect(headers()).toEqual(['Scope', 'Store', 'Reset']);
  });

  it('clears a choice whose requirement stops holding, with Undo until the next change', () => {
    renderRequest(tree());
    fireEvent.click(radio('Per run'));
    fireEvent.click(radio('In the RunSpec'));
    fireEvent.click(radio('Fleet-wide'));
    expect(radio('In the RunSpec').checked).toBe(false);
    expect(screen.getByTestId('related-cleared').textContent).toContain(
      'Cleared: needs Scope: Per run',
    );
    fireEvent.click(screen.getByTestId('related-undo'));
    expect(radio('Per run').checked).toBe(true);
    expect(radio('In the RunSpec').checked).toBe(true);
    expect(screen.queryByTestId('related-cleared')).toBeNull();
  });

  it('submits the chosen labels per header', () => {
    const { onRespond } = renderRequest(tree());
    const submit = screen.getByTestId('feedback-response-submit') as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(radio('Per run'));
    fireEvent.click(radio('In the RunSpec'));
    fireEvent.click(submit);
    expect(onRespond).toHaveBeenCalledWith('fb-related-tree', {
      answers: { Scope: ['Per run'], Store: ['In the RunSpec'] },
    });
  });
});

describe('a matrix of two questions', () => {
  it('draws rows by columns, each cell named "<row> × <column>", unavailable cells greyed', () => {
    layout(800, 1280);
    renderRequest(matrix());
    const grid = screen.getByTestId('related-matrix');
    const cells = within(grid).getAllByTestId('related-matrix-cell');
    expect(cells.map(cell => cell.getAttribute('aria-label'))).toEqual([
      'SQLite × On the laptop',
      'SQLite × On the hub',
      'SQLite × Managed cloud',
      'Postgres × On the laptop',
      'Postgres × On the hub',
      'Postgres × Managed cloud',
      'Redis × On the laptop',
      'Redis × On the hub',
      'Redis × Managed cloud',
    ]);
    expect(cells.map(cell => cell.getAttribute('data-available'))).toEqual([
      'true',
      'false',
      'false',
      'false',
      'true',
      'true',
      'true',
      'true',
      'false',
    ]);
  });

  it('moves with the arrow keys, skipping cells that cannot be chosen, and chooses both answers', () => {
    layout(800, 1280);
    const { onRespond } = renderRequest(matrix());
    const cell = (name: string) => screen.getByRole('gridcell', { name });
    const start = cell('SQLite × On the laptop');
    expect(start.tabIndex).toBe(0);
    start.focus();
    fireEvent.keyDown(start, { key: 'ArrowDown' });
    // Postgres × On the laptop cannot be chosen: the focus lands on Redis's.
    expect(document.activeElement).toBe(cell('Redis × On the laptop'));
    fireEvent.keyDown(document.activeElement!, { key: 'ArrowRight' });
    expect(document.activeElement).toBe(cell('Redis × On the hub'));
    fireEvent.click(document.activeElement!);
    expect(cell('Redis × On the hub').getAttribute('aria-selected')).toBe('true');
    fireEvent.click(screen.getByTestId('feedback-response-submit'));
    expect(onRespond).toHaveBeenCalledWith('fb-related-matrix', {
      answers: { Database: ['Redis'], Deploy: ['On the hub'] },
    });
  });

  it('gives each cell one role and one state: the cell itself, with no button inside', () => {
    layout(800, 1280);
    renderRequest(matrix());
    const cell = (name: string) => screen.getByRole('gridcell', { name });
    // Enter on a cell that can be chosen chooses it.
    const chosen = cell('Postgres × Managed cloud');
    chosen.focus();
    fireEvent.keyDown(chosen, { key: 'Enter' });
    expect(chosen.getAttribute('role')).toBe('gridcell');
    expect(chosen.getAttribute('aria-selected')).toBe('true');
    expect(chosen.getAttribute('aria-disabled')).toBeNull();
    expect(chosen.tabIndex).toBe(0);
    // An unavailable cell is focusable by the arrows but not chosen by Space.
    const unavailable = cell('SQLite × On the hub');
    fireEvent.keyDown(unavailable, { key: ' ' });
    expect(unavailable.getAttribute('role')).toBe('gridcell');
    expect(unavailable.getAttribute('aria-selected')).toBe('false');
    expect(unavailable.getAttribute('aria-disabled')).toBe('true');
    expect(unavailable.tabIndex).toBe(-1);
    expect(chosen.getAttribute('aria-selected')).toBe('true');
    // No inner control carries a second role or state.
    const grid = screen.getByRole('grid');
    expect(within(grid).queryAllByRole('button')).toHaveLength(0);
    expect(grid.querySelector('[aria-pressed]')).toBeNull();
  });

  it("shows a column's description under its header, and each of its cells points to it", () => {
    layout(800, 1280);
    const item = matrix();
    item.questions![1]!.options[1]!.description = 'Runs beside the hub; no laptop needed.';
    renderRequest(item);
    const header = screen.getByRole('columnheader', { name: /On the hub/ });
    expect(header.textContent).toContain('Runs beside the hub; no laptop needed.');
    const cell = screen.getByRole('gridcell', { name: 'Postgres × On the hub' });
    expect(cell.getAttribute('title')).toBeNull();
    const described = document.getElementById(cell.getAttribute('aria-describedby')!);
    expect(described?.textContent).toBe('Runs beside the hub; no laptop needed.');
    // A column without a description points nowhere.
    const plain = screen.getByRole('gridcell', { name: 'Postgres × Managed cloud' });
    expect(plain.getAttribute('aria-describedby')).toBeNull();
  });

  it('asks the two questions in order below 600 px, and when the grid does not fit', () => {
    layout(800, 390);
    renderRequest(matrix());
    expect(screen.queryByTestId('related-matrix')).toBeNull();
    const headers = () => screen.getAllByTestId('related-question').map(el => el.dataset['header']);
    expect(headers()).toEqual(['Database']);
    fireEvent.click(radio('Postgres'));
    expect(headers()).toEqual(['Database', 'Deploy']);
    expect(radio('On the laptop').getAttribute('aria-disabled')).toBe('true');
    cleanup();
    layout(300, 1280);
    renderRequest(matrix());
    expect(screen.queryByTestId('related-matrix')).toBeNull();
  });
});

describe('links in an option description', () => {
  /** The real resolver over a workspace holding `specs/Auth.md`, asked as session `asker`. */
  function renderWithLinks() {
    const asked: string[] = [];
    const resolver = new TerminalLinkResolver({
      viewedSessionId: () => 'viewed',
      canResolvePaths: () => true,
      snapshotId: () => undefined,
      directory: () => undefined,
      refreshDirectory: async () => undefined,
      lookupSession: async () => null,
      resolvePath: async (sessionId, request) => {
        asked.push(`${sessionId}:${request.token}`);
        if (request.token === 'docs/Config.md') {
          return [
            { path: 'docs/Config.md', exists: true },
            { path: 'archive/docs/Config.md', exists: true },
          ];
        }
        return request.token === 'specs/Auth.md'
          ? [
              {
                path: 'specs/Auth.md',
                exists: true,
                ...(request.line ? { line: request.line } : {}),
              },
            ]
          : [];
      },
      fileExists: async () => false,
    });
    const item = tree();
    item.questions![0]!.options[0]!.description =
      'Cites specs/Auth.md:12, docs/Config.md and https://example.com/rfc, not docs/missing.md.';
    const onOpenFileLink = vi.fn();
    render(() => (
      <FeedbackResponse
        feedbackId={item.id}
        feedbackType={item.type}
        question={item.question}
        questions={item.questions!}
        onRespond={vi.fn()}
        linkify={text => linkDescription(resolver, 'asker', text)}
        onOpenFileLink={onOpenFileLink}
      />
    ));
    return { onOpenFileLink, asked };
  }

  /** The file links once the resolver has answered: the unique one, then the ambiguous one. */
  async function fileLinks() {
    await screen.findAllByTestId('activity-file-link');
    return screen.getAllByTestId('activity-file-link');
  }

  it('opens a resolved workspace path in the files sidebar', async () => {
    const { onOpenFileLink, asked } = renderWithLinks();
    const [link] = await fileLinks();
    expect(link!.textContent).toBe('specs/Auth.md:12');
    fireEvent.click(link!);
    expect(onOpenFileLink).toHaveBeenCalledWith({ path: 'specs/Auth.md', exists: true, line: 12 });
    // Resolved in the asking session's workspace.
    expect(asked).toContain('asker:specs/Auth.md');
  });

  it('asks which file to open when a path has several candidates, as the feed does', async () => {
    const { onOpenFileLink } = renderWithLinks();
    const ambiguous = (await fileLinks()).find(link => link.textContent === 'docs/Config.md')!;
    expect(ambiguous.getAttribute('data-ambiguous')).toBe('true');
    fireEvent.click(ambiguous);
    // Nothing opens until a candidate is chosen from the shared popover.
    expect(onOpenFileLink).not.toHaveBeenCalled();
    const popover = screen.getByTestId('activity-file-link-popover');
    const candidates = within(popover).getAllByTestId('activity-file-link-candidate');
    expect(candidates.map(candidate => candidate.textContent)).toEqual([
      'docs/Config.md',
      'archive/docs/Config.md',
    ]);
    fireEvent.click(candidates[1]!);
    expect(onOpenFileLink).toHaveBeenCalledWith({ path: 'archive/docs/Config.md', exists: true });
  });

  it('leaves a path that does not resolve as plain text', async () => {
    renderWithLinks();
    expect((await fileLinks()).map(link => link.textContent)).toEqual([
      'specs/Auth.md:12',
      'docs/Config.md',
    ]);
    expect(screen.getByText(/not docs\/missing\.md\./)).toBeTruthy();
  });

  it('opens a URL in a new tab', async () => {
    renderWithLinks();
    const url = (await screen.findByTestId('activity-url-link')) as HTMLAnchorElement;
    expect(url.getAttribute('href')).toBe('https://example.com/rfc');
    expect(url.target).toBe('_blank');
    expect(url.rel).toBe('noopener noreferrer');
  });
});
