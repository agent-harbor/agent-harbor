/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ring in the app shell (specs/WebUI-PRD.md § Incoming Calls,
 * WCALL-AREQ1): a call rings as a toast on every page of the shell, those
 * with the shell's bar and those with their own, and an answer from this tab
 * hands its call to the shell's owner.
 *
 * The real `AppShellView` and `RingToast` render over the calls stand-in
 * (stand-ins/calls.ts: a scripted ring stream and responses, no network, no
 * microphone). Mock justification, as in app-shell-layout.test.tsx: the router
 * (the bar only reads the path), the footer (its own tests; it reads the API)
 * and the left sidebar's tree (a marker).
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import type { JSX } from 'solid-js';

import { AppShellView } from '../AppShell';
import { FakeInboxProvider } from '../../../stand-ins/inbox';
import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createFakeWorkspaceSwitcher } from '../../../stand-ins/workspaces';
import { createStandInExecutorSummary } from '../../../stand-ins/executors';
import { createStandInCalls, STORY_URGENT_RING } from '../../../stand-ins/calls';
import type { AnsweredCall, CallsServices } from '~/lib/voice/calls/rings';

vi.mock('@solidjs/router', () => ({
  A: (props: { href: string; children: JSX.Element }) => <a href={props.href}>{props.children}</a>,
  useLocation: () => ({ pathname: '/settings' }),
  useNavigate: () => () => {},
}));
vi.mock('../Footer', () => ({ Footer: () => <footer /> }));
vi.mock('../../sidebar/WorkspaceSidebar', () => ({
  WorkspaceSidebar: () => <nav data-testid="shell-tree">tree</nav>,
}));

afterEach(() => {
  cleanup();
  document.title = '';
});

function renderShell(options: {
  navbar?: boolean;
  calls?: CallsServices;
  onCallAnswered?: (call: AnsweredCall) => void;
}) {
  return render(() => (
    <FakeInboxProvider>
      <AppShellView
        navbar={options.navbar ?? true}
        title="Settings"
        workspaceSwitcher={createFakeWorkspaceSwitcher()}
        search={{ complete: async () => [], onSelect: () => {} }}
        executors={createStandInExecutorSummary()}
        sidebar={createStandInWorkspaceSidebarServices({ fleet: false })}
        {...(options.calls ? { calls: options.calls } : {})}
        {...(options.onCallAnswered ? { onCallAnswered: options.onCallAnswered } : {})}
      >
        <p data-testid="page">page</p>
      </AppShellView>
    </FakeInboxProvider>
  ));
}

// The file's first test pays the cold module load of the shell; on a loaded
// host that exceeds Vitest's default 5 s, which says nothing about the ring.
describe('the ring in the app shell (WCALL-AREQ1)', { timeout: 20_000 }, () => {
  it('wcall_areq1_a_ring_shows_on_a_page_with_the_shell_bar', () => {
    renderShell({ calls: createStandInCalls({ rings: [STORY_URGENT_RING] }).services });
    expect(screen.getByTestId('page')).toBeTruthy();
    expect(screen.getAllByTestId('call-ring-toast')).toHaveLength(1);
    expect(screen.getByRole('alertdialog')).toBeTruthy();
  });

  it('wcall_areq1_a_ring_shows_on_a_page_with_its_own_bar', () => {
    renderShell({
      navbar: false,
      calls: createStandInCalls({ rings: [STORY_URGENT_RING] }).services,
    });
    expect(screen.queryByTestId('navbar-main')).toBeNull();
    expect(screen.getAllByTestId('call-ring-toast')).toHaveLength(1);
  });

  it('wcall_areq1_one_toast_region_however_the_page_changes_its_bar', () => {
    renderShell({ calls: createStandInCalls({ rings: [STORY_URGENT_RING] }).services });
    expect(screen.getAllByTestId('call-ring-toasts')).toHaveLength(1);
  });

  it('wcall_areq1_without_calls_services_the_shell_rings_nothing', () => {
    renderShell({});
    expect(screen.queryByTestId('call-ring-toasts')).toBeNull();
    expect(screen.getByTestId('page')).toBeTruthy();
  });

  it('wcall_areq1_an_answer_from_this_tab_hands_its_call_to_the_shell_owner', async () => {
    const answered: AnsweredCall[] = [];
    const calls = createStandInCalls({
      rings: [STORY_URGENT_RING],
      respond: () => ({ won: true, outcome: 'answered', callId: 'call-42' }),
    });
    renderShell({ calls: calls.services, onCallAnswered: call => answered.push(call) });
    fireEvent.click(screen.getByRole('button', { name: /^Answer/ }));
    await waitFor(() => expect(answered).toHaveLength(1));
    expect(answered[0]?.callId).toBe('call-42');
    expect(answered[0]?.ring.ringId).toBe(STORY_URGENT_RING.ringId);
    await waitFor(() => expect(screen.queryByTestId('call-ring-toast')).toBeNull());
  });
});
