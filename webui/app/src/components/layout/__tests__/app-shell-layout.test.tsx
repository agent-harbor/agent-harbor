/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shell's one layout rule (specs/Design-System/WebUI-Design-Brief.md,
 * WUI-SH-10 and WUI-SH-11; specs/Design-System/WebUI/top-bar.md, TOP-66):
 * the left sidebar is open by default on every page of the shell, both
 * sidebar toggles are always drawn at the same places, the right one disabled
 * on a page with no side panel, a page's side panel goes in the right
 * sidebar, and the open or closed choice holds on the next page.
 *
 * The real `AppShellView` renders. Mock justification: the router (the bar
 * only reads the path), the footer (its own tests; it reads the API and the
 * app's contexts) and the left sidebar's tree (a marker: the test sees only whether the
 * shell draws it).
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal, Show, type JSX } from 'solid-js';

import { AppShellView } from '../AppShell';
import { ShellSidePanel } from '../ShellSidePanel';
import { FakeInboxProvider } from '../../../stand-ins/inbox';
import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createFakeWorkspaceSwitcher } from '../../../stand-ins/workspaces';
import { createStandInExecutorSummary } from '../../../stand-ins/executors';

vi.mock('@solidjs/router', () => ({
  A: (props: { href: string; children: JSX.Element }) => <a href={props.href}>{props.children}</a>,
  useLocation: () => ({ pathname: '/settings' }),
  useNavigate: () => () => {},
}));
vi.mock('../Footer', () => ({ Footer: () => <footer /> }));
vi.mock('../../sidebar/WorkspaceSidebar', () => ({
  WorkspaceSidebar: () => <nav data-testid="shell-tree">tree</nav>,
}));

afterEach(cleanup);

function renderShell(page: () => JSX.Element, navbar = true) {
  return render(() => (
    <FakeInboxProvider>
      <AppShellView
        navbar={navbar}
        title="Settings"
        workspaceSwitcher={createFakeWorkspaceSwitcher()}
        search={{ complete: async () => [], onSelect: () => {} }}
        executors={createStandInExecutorSummary()}
        sidebar={createStandInWorkspaceSidebarServices({ fleet: false })}
      >
        <>{page()}</>
      </AppShellView>
    </FakeInboxProvider>
  ));
}

const leftToggle = () => screen.getByTestId('task-details-left-sidebar-toggle');
const rightToggle = () => screen.getByTestId('task-details-right-sidebar-toggle');

describe('the shell layout (WUI-SH-10, WUI-SH-11, TOP-66)', () => {
  it('wui_sh_10_the_left_sidebar_is_open_by_default_on_a_page_of_the_shell', () => {
    renderShell(() => <p data-testid="page">page</p>);
    expect(screen.getByTestId('shell-tree')).toBeTruthy();
    expect(screen.getByTestId('page')).toBeTruthy();
    expect(leftToggle().getAttribute('aria-pressed')).toBe('true');
  });

  it('top_66_both_toggles_are_drawn_and_the_right_one_is_disabled_without_a_side_panel', () => {
    renderShell(() => <p>page</p>);
    const bar = screen.getByTestId('navbar-main');
    // The left toggle leads the row, before the menu; the right one ends it.
    expect(bar.firstElementChild?.contains(leftToggle())).toBe(true);
    expect(
      leftToggle().compareDocumentPosition(screen.getByRole('button', { name: 'Menu' })) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(bar.lastElementChild?.contains(rightToggle())).toBe(true);
    expect((rightToggle() as HTMLButtonElement).disabled).toBe(true);
    expect(rightToggle().getAttribute('title')).toBe('This page has no side panel');
    expect(rightToggle().getAttribute('aria-pressed')).toBe('false');
    expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
  });

  it('wui_sh_11_a_side_panel_goes_in_the_right_sidebar_and_enables_its_toggle', () => {
    const [selected, setSelected] = createSignal<string | null>(null);
    renderShell(() => (
      <ShellSidePanel label="inspector" revealOn={selected()}>
        <Show when={selected()} fallback={<p>Select something</p>}>
          {id => <p data-testid="detail">{id()}</p>}
        </Show>
      </ShellSidePanel>
    ));
    expect((rightToggle() as HTMLButtonElement).disabled).toBe(false);
    const panel = screen.getByTestId('task-details-files-panel');
    expect(panel.textContent).toContain('Select something');
    // Hidden by the user, the panel comes back when something is opened in it.
    fireEvent.click(rightToggle(), { detail: 0 });
    expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
    setSelected('role-1');
    expect(screen.getByTestId('task-details-files-panel').textContent).toContain('role-1');
  });

  it('top_66_the_open_or_closed_choice_holds_on_the_next_page', () => {
    renderShell(() => <p>page</p>);
    fireEvent.click(leftToggle(), { detail: 0 });
    expect(screen.queryByTestId('shell-tree')).toBeNull();
    cleanup();
    renderShell(() => <p>next page</p>);
    expect(screen.queryByTestId('shell-tree')).toBeNull();
    expect(leftToggle().getAttribute('aria-pressed')).toBe('false');
  });

  it('a_page_with_its_own_top_bar_gets_no_shell_bar_and_no_shell_sidebars', () => {
    renderShell(() => <p data-testid="page">page</p>, false);
    expect(screen.queryByTestId('navbar')).toBeNull();
    expect(screen.queryByTestId('shell-tree')).toBeNull();
    expect(screen.getByTestId('page')).toBeTruthy();
  });
});
