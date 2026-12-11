/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ring in the app shell (specs/WebUI-PRD.md § Incoming Calls,
 * WCALL-AREQ1): a call rings as a toast on every page of the shell, those
 * with the shell's bar and those with their own, and an answer from this tab
 * hands its call to the shell's owner. The answered call's panel takes the
 * right sidebar's place on a page that shows one, whether the shell's or the
 * page's own, and is an overlay of the same width on a page without one
 * (WCALL-AREQ4).
 *
 * The real `AppShellView` and `RingToast` render over the calls stand-in
 * (stand-ins/calls.ts: a scripted ring stream and responses, no network, no
 * microphone). Mock justification, as in app-shell-layout.test.tsx: the router
 * (the bar only reads the path), the footer (its own tests; it reads the API)
 * and the left sidebar's tree (a marker).
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import type { Accessor, JSX } from 'solid-js';

import { TaskDetailsShell } from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';
import { TaskDetailsLayoutVM } from '@agent-harbor/webui-shared/viewmodel/task-details-layout-vm';

import { AppShellView } from '../AppShell';
import { ShellSidePanel } from '../ShellSidePanel';
import { FakeInboxProvider } from '../../../stand-ins/inbox';
import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createFakeWorkspaceSwitcher } from '../../../stand-ins/workspaces';
import { createStandInExecutorSummary } from '../../../stand-ins/executors';
import { createStandInCall, createStandInCalls, STORY_URGENT_RING } from '../../../stand-ins/calls';
import type { AnsweredCallServices } from '~/lib/voice/calls/answered';
import type { AnsweredCall, CallsServices, Ring } from '~/lib/voice/calls/rings';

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
  answeredCalls?: AnsweredCallServices;
  onCallAnswered?: (call: AnsweredCall) => void;
  onCallDisplay?: (callId: string) => void;
  page?: () => JSX.Element;
  ringAlert?: (rings: Accessor<Ring[]>) => void;
}) {
  return render(() => (
    <FakeInboxProvider>
      <AppShellView
        navbar={options.navbar ?? true}
        title="Settings"
        workspaceSwitcher={createFakeWorkspaceSwitcher()}
        search={{ sources: [], navigate: () => {} }}
        executors={createStandInExecutorSummary()}
        sidebar={createStandInWorkspaceSidebarServices({ fleet: false })}
        {...(options.calls ? { calls: options.calls } : {})}
        {...(options.onCallAnswered ? { onCallAnswered: options.onCallAnswered } : {})}
        {...(options.onCallDisplay ? { onCallDisplay: options.onCallDisplay } : {})}
        {...(options.answeredCalls ? { answeredCalls: options.answeredCalls } : {})}
        {...(options.ringAlert ? { ringAlert: options.ringAlert } : {})}
      >
        {options.page ? options.page() : <p data-testid="page">page</p>}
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

  it('wcall_areq9_a_call_shown_on_this_tab_is_handed_to_the_shell_owner', () => {
    const shown: string[] = [];
    const calls = createStandInCalls({ rings: [] });
    renderShell({ calls: calls.services, onCallDisplay: callId => shown.push(callId) });
    calls.emit({
      event: 'display',
      callId: 'call-42',
      title: STORY_URGENT_RING.title,
      surface: calls.services.surface.id,
    });
    calls.emit({ event: 'display', callId: 'call-43', title: 'Elsewhere', surface: 'tv-1' });
    expect(shown).toEqual(['call-42']);
  });

  it('wcall_areq2_the_ring_alert_follows_the_rings_that_still_ring', async () => {
    let ringing: Accessor<Ring[]> | undefined;
    const calls = createStandInCalls({
      rings: [STORY_URGENT_RING],
      respond: () => ({ won: true, outcome: 'answered', callId: 'call-42' }),
    });
    renderShell({ calls: calls.services, ringAlert: rings => (ringing = rings) });
    expect(ringing?.().map(r => r.ringId)).toEqual([STORY_URGENT_RING.ringId]);
    fireEvent.click(screen.getByRole('button', { name: /^Answer/ }));
    await waitFor(() => expect(ringing?.()).toEqual([]));
  });

  it('wcall_areq3_a_blocked_microphone_links_to_the_browsers_help', async () => {
    const calls = createStandInCalls({ rings: [STORY_URGENT_RING], microphone: 'denied' });
    renderShell({ calls: calls.services });
    fireEvent.click(screen.getByRole('button', { name: /^Answer/ }));
    const notice = await screen.findByTestId('incoming-notice');
    expect(notice.textContent).toContain('The microphone is blocked');
    const help = screen.getByTestId('call-ring-toast').querySelector('a');
    expect(help?.getAttribute('href')).toMatch(/^https:\/\//);
  });

  it('wcall_areq4_an_answered_call_opens_its_panel_in_the_shell', async () => {
    const rings = createStandInCalls({
      rings: [STORY_URGENT_RING],
      respond: () => ({ won: true, outcome: 'answered', callId: 'call-42' }),
    });
    const call = createStandInCall();
    renderShell({ calls: rings.services, answeredCalls: { call: call.services } });
    fireEvent.click(screen.getByRole('button', { name: /^Answer/ }));
    const panel = await screen.findByTestId('active-call-panel');
    expect(panel.textContent).toContain(STORY_URGENT_RING.title);
    expect(call.log).toContain('subscribe call-42');
    // No media here: the answer's microphone is released at once.
    expect(rings.log).toContain('release');
    expect(screen.getByTestId('page')).toBeTruthy();
  });

  it('wcall_areq4_the_panel_collapses_into_the_bar_and_reopens', async () => {
    const rings = createStandInCalls({ rings: [STORY_URGENT_RING] });
    renderShell({ calls: rings.services, answeredCalls: { call: createStandInCall().services } });
    fireEvent.click(screen.getByRole('button', { name: /^Answer/ }));
    fireEvent.click(await screen.findByTestId('call-collapse'));
    expect(screen.queryByTestId('active-call-panel')).toBeNull();
    // A row of the shell's bottom band, above the status bar (WCALL-AREQ4).
    const bar = screen.getByTestId('call-bar');
    const band = screen.getByTestId('app-shell-band');
    expect(band.contains(bar)).toBe(true);
    const footer = screen.getByRole('contentinfo');
    expect(band.compareDocumentPosition(footer) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(screen.getByTestId('call-bar-open'));
    expect(screen.getByTestId('active-call-panel')).toBeTruthy();
  });

  it('wcall_areq4_an_ended_call_stays_until_closed', async () => {
    const rings = createStandInCalls({ rings: [STORY_URGENT_RING] });
    const call = createStandInCall();
    renderShell({ calls: rings.services, answeredCalls: { call: call.services } });
    fireEvent.click(screen.getByRole('button', { name: /^Answer/ }));
    fireEvent.click(await screen.findByTestId('call-hang-up'));
    await waitFor(() => expect(screen.getByTestId('call-ended').textContent).toBe('You hung up.'));
    expect(screen.queryByTestId('call-collapse')).toBeNull();
    fireEvent.click(screen.getByTestId('active-call-close'));
    expect(screen.queryByTestId('active-call-panel')).toBeNull();
  });
});

describe('the call panel in the right sidebar (WCALL-AREQ4)', { timeout: 20_000 }, () => {
  function answer(page?: () => JSX.Element, navbar = true) {
    const rings = createStandInCalls({ rings: [STORY_URGENT_RING] });
    renderShell({
      navbar,
      calls: rings.services,
      answeredCalls: { call: createStandInCall().services },
      ...(page ? { page } : {}),
    });
    fireEvent.click(screen.getByRole('button', { name: /^Answer/ }));
  }
  /** The page's own sidebar contents: still mounted, shown only while the call doesn't hold the place. */
  const ownContents = () => screen.getByTestId('side').closest('[data-testid="right-sidebar-own"]');
  const shown = (el: Element | null) => (el as HTMLElement | null)?.style.display !== 'none';

  it('wcall_areq4_the_panel_takes_the_shells_right_sidebar_and_gives_it_back', async () => {
    answer(() => (
      <ShellSidePanel label="inspector">
        <p data-testid="side">the inspector</p>
      </ShellSidePanel>
    ));
    const panel = await screen.findByTestId('active-call-panel');
    const sidebar = screen.getByTestId('task-details-files-panel');
    expect(sidebar.contains(panel)).toBe(true);
    expect(panel.getAttribute('data-placement')).toBe('sidebar');
    // The sidebar's own contents stay mounted, hidden while the call holds the place.
    expect(screen.getByTestId('side')).toBeTruthy();
    expect(shown(ownContents())).toBe(false);
    // Collapsed into the bar: the contents come back.
    fireEvent.click(screen.getByTestId('call-collapse'));
    expect(screen.queryByTestId('active-call-panel')).toBeNull();
    expect(shown(ownContents())).toBe(true);
    expect(screen.getByTestId('app-shell-band').contains(screen.getByTestId('call-bar'))).toBe(
      true,
    );
    // Reopened: the place again.
    fireEvent.click(screen.getByTestId('call-bar-open'));
    expect(sidebar.contains(screen.getByTestId('active-call-panel'))).toBe(true);
    expect(shown(ownContents())).toBe(false);
  });

  it('wcall_areq4_the_panel_takes_the_right_sidebar_of_a_page_with_its_own_bar', async () => {
    answer(
      () => (
        <TaskDetailsShell
          layout={new TaskDetailsLayoutVM()}
          resizable
          taskList={<div>tasks</div>}
          center={<p data-testid="page">page</p>}
          files={<p data-testid="side">changes</p>}
        />
      ),
      false,
    );
    const panel = await screen.findByTestId('active-call-panel');
    expect(screen.getByTestId('task-details-files-panel').contains(panel)).toBe(true);
    expect(shown(ownContents())).toBe(false);
  });

  it('wcall_areq4_the_closed_ended_call_gives_the_place_back', async () => {
    answer(() => (
      <ShellSidePanel label="inspector">
        <p data-testid="side">the inspector</p>
      </ShellSidePanel>
    ));
    fireEvent.click(await screen.findByTestId('call-hang-up'));
    await waitFor(() => expect(screen.getByTestId('call-ended')).toBeTruthy());
    expect(shown(ownContents())).toBe(false);
    fireEvent.click(screen.getByTestId('active-call-close'));
    expect(screen.queryByTestId('active-call-panel')).toBeNull();
    expect(shown(ownContents())).toBe(true);
  });

  it('wcall_areq4_without_a_right_sidebar_the_panel_is_an_overlay_of_its_width', async () => {
    answer();
    const panel = await screen.findByTestId('active-call-panel');
    expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
    expect(panel.getAttribute('data-placement')).toBe('overlay');
    expect(screen.getByTestId('page')).toBeTruthy();
  });
});
