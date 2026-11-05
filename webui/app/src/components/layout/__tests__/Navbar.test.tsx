/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';
import type { Workspace } from '@agent-harbor/rest-client';

import { BreadcrumbProvider } from '../../../contexts/BreadcrumbContext';
import { Navbar } from '../Navbar';

vi.mock('@solidjs/router', () => ({
  A: (props: any) => (
    <a href={props.href} class={props.class} aria-current={props['aria-current']}>
      {props.children}
    </a>
  ),
  useLocation: () => ({ pathname: '/' }),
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

function renderNavbar(props: Parameters<typeof Navbar>[0] = {}) {
  return render(() => (
    <BreadcrumbProvider>
      <Navbar {...props} />
    </BreadcrumbProvider>
  ));
}

describe('Navbar', () => {
  afterEach(() => {
    cleanup();
  });

  it('has no brand label and no inert default workspace switcher (TDP-AREQ8)', () => {
    renderNavbar();

    expect(screen.queryByRole('heading', { name: 'Agent Harbor' })).toBeNull();
    expect(screen.queryAllByText('Agent Harbor')).toHaveLength(0);
    expect(screen.getByRole('button', { name: 'Menu' })).toBeTruthy();
  });

  it('shows the workspace switcher when there is a real workspace choice', () => {
    renderNavbar({
      workspaces: [
        workspace(),
        workspace({
          id: 'team',
          name: 'Team Workspace',
          slug: 'team-workspace',
          repoCount: 3,
          isDefault: false,
        }),
      ],
      currentWorkspace: workspace(),
    });

    expect(screen.getAllByText('Agent Harbor')).toHaveLength(1);
  });
});
