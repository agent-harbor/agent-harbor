/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ2 (specs/WebUI-Task-Details-Page.md): the task details page has one
 * top bar. Its own header carries the menu, the priority light, the
 * breadcrumb and the inbox, so the global navbar (logo, links, a second
 * breadcrumb trail) is not rendered above it. Every other route keeps the
 * navbar.
 *
 * The real `AppLayout` renders. Mock justification: the router (the layout
 * only reads the path), the navbar and the footer (shell pieces with their own
 * tests, replaced by markers so the test sees only whether the navbar is
 * mounted), and the inbox provider (it polls the inbox API, which has nothing
 * to do with the layout decision).
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';
import type { JSX } from 'solid-js';

import AppLayout from '../(app)';

const routerState = vi.hoisted(() => ({ pathname: '/' }));

vi.mock('@solidjs/router', () => ({
  useLocation: () => ({
    get pathname() {
      return routerState.pathname;
    },
  }),
}));

vi.mock('../../components/layout/Navbar', () => ({
  Navbar: () => <header data-testid="app-navbar">App navigation</header>,
}));
vi.mock('../../components/layout/Footer', () => ({
  Footer: () => <footer data-testid="app-footer">App footer</footer>,
}));
vi.mock('../../components/common/InboxNavigation', () => ({
  InboxNavigation: () => <div data-testid="inbox-navigation" />,
}));
vi.mock('../../components/platform/HostedAuthGate', () => ({
  HostedAuthGate: (props: { children: JSX.Element }) => <>{props.children}</>,
}));
vi.mock('../../contexts/InboxContext', () => ({
  InboxProvider: (props: { children: JSX.Element }) => <>{props.children}</>,
}));

afterEach(cleanup);

function renderAt(pathname: string) {
  routerState.pathname = pathname;
  render(() => (
    <AppLayout location={{} as never} params={{}} data={undefined}>
      <p data-testid="page">page</p>
    </AppLayout>
  ));
}

describe('app layout and the task details top bar', () => {
  it('tdp_areq2_no_global_navbar_on_the_task_details_route', () => {
    renderAt('/tasks/session-1');
    expect(screen.queryByTestId('app-navbar')).toBeNull();
    expect(screen.getByTestId('page')).toBeTruthy();
    expect(screen.getByTestId('app-footer')).toBeTruthy();
  });

  it('tdp_areq2_every_other_route_keeps_the_navbar', () => {
    for (const path of ['/', '/analytics', '/settings', '/portal/credentials', '/traffic/s-1']) {
      cleanup();
      renderAt(path);
      expect(screen.getByTestId('app-navbar'), path).toBeTruthy();
    }
  });

  it('tdp_areq2_a_path_that_only_looks_like_tasks_keeps_the_navbar', () => {
    renderAt('/tasks');
    expect(screen.getByTestId('app-navbar')).toBeTruthy();
    cleanup();
    renderAt('/taskset/1');
    expect(screen.getByTestId('app-navbar')).toBeTruthy();
  });
});
