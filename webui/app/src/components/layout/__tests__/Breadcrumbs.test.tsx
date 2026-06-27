/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { onMount } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import { BreadcrumbProvider, useBreadcrumbs } from '../../../contexts/BreadcrumbContext';
import { Breadcrumbs } from '../Breadcrumbs';

vi.mock('@solidjs/router', () => ({
  A: (props: any) => (
    <a href={props.href} class={props.class} title={props.title}>
      {props.children}
    </a>
  ),
}));

function BreadcrumbFixture() {
  const { setBreadcrumbs } = useBreadcrumbs();

  onMount(() => {
    setBreadcrumbs([
      { label: 'agent-harbor', onClick: () => {} },
      {
        label:
          'vm-session-ah-linux-nixos-24.11-agent-harbor-startingpoint-ce783cc5d-dirty-4d94b09c7efd',
        href: '/tasks/vm-session-ah-linux-nixos-24.11-agent-harbor-startingpoint-ce783cc5d-dirty-4d94b09c7efd',
      },
      {
        label:
          'Task vm-session-ah-linux-nixos-24.11-agent-harbor-startingpoint-ce783cc5d-dirty-4d94b09c7efd',
      },
    ]);
  });

  return <Breadcrumbs />;
}

describe('Breadcrumbs', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders long task route crumbs as bounded truncating labels', async () => {
    render(() => (
      <BreadcrumbProvider>
        <BreadcrumbFixture />
      </BreadcrumbProvider>
    ));

    const nav = await screen.findByRole('navigation', { name: 'Breadcrumb' });
    expect(nav.className).toContain('min-w-0');
    expect(nav.className).toContain('overflow-hidden');

    const sessionCrumb = screen.getByText(
      'vm-session-ah-linux-nixos-24.11-agent-harbor-startingpoint-ce783cc5d-dirty-4d94b09c7efd',
    );
    expect(sessionCrumb.className).toContain('truncate');
    expect(sessionCrumb.className).toContain('max-w-[10rem]');
    expect(sessionCrumb.getAttribute('title')).toBe(sessionCrumb.textContent);

    const taskCrumb = screen.getByText(
      'Task vm-session-ah-linux-nixos-24.11-agent-harbor-startingpoint-ce783cc5d-dirty-4d94b09c7efd',
    );
    expect(taskCrumb.className).toContain('truncate');
    expect(taskCrumb.className).toContain('max-w-[18rem]');
    expect(taskCrumb.getAttribute('title')).toBe(taskCrumb.textContent);
  });
});
