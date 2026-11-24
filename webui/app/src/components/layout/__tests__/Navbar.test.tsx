/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';
import type { Workspace } from '@agent-harbor/rest-client';

import { BreadcrumbProvider } from '../../../contexts/BreadcrumbContext';
import { Navbar } from '../Navbar';
import { createStandInExecutorSummary } from '../../../stand-ins/executors';

vi.mock('@solidjs/router', () => ({
  A: (props: any) => (
    <a href={props.href} class={props.class} aria-current={props['aria-current']}>
      {props.children}
    </a>
  ),
  useLocation: () => ({ pathname: '/dashboard' }),
}));

vi.mock('../ExecutorSummary', () => ({
  ExecutorSummary: () => <div data-testid="executor-summary" />,
}));

function workspace(overrides: Partial<Workspace> = {}): Workspace {
  return {
    id: 'default',
    name: 'Agent Harbor',
    slug: 'agent-harbor',
    repoCount: 0,
    createdAt: '',
    isDefault: true,
    ...overrides,
  };
}

function renderNavbar(props: Partial<Parameters<typeof Navbar>[0]> = {}) {
  return render(() => (
    <BreadcrumbProvider>
      <Navbar executors={createStandInExecutorSummary()} {...props} />
    </BreadcrumbProvider>
  ));
}

describe('Navbar', () => {
  afterEach(() => {
    cleanup();
  });

  it('is the shell bar: the menu, the workspace item and the page title (TDP-AREQ2, TDP-AREQ8)', () => {
    renderNavbar();

    expect(screen.getByRole('button', { name: 'Menu' })).toBeTruthy();
    // The workspace crumb on every page, the default workspace without data.
    expect(screen.getByRole('button', { name: 'Workspace: Agent Harbor' })).toBeTruthy();
    // The route's menu entry is the page's title.
    expect(screen.getByRole('heading', { level: 1, name: 'Dashboard' })).toBeTruthy();
  });

  it('shows the current workspace of its services', () => {
    const team = workspace({
      id: 'team',
      name: 'Team Workspace',
      slug: 'team-workspace',
      repoCount: 3,
      isDefault: false,
    });
    renderNavbar({
      workspaceSwitcher: { workspaces: () => [workspace(), team], current: () => team },
    });

    expect(screen.getByRole('button', { name: 'Workspace: Team Workspace' })).toBeTruthy();
  });

  it('carries the shell bar search when the route supplies one (TDP-AREQ20)', () => {
    renderNavbar({ search: { complete: async () => [], onSelect: () => {} } });

    expect(screen.getByTestId('navbar-search')).toBeTruthy();
  });
});
