// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, expect, it } from 'vitest';

import { sessionHandleDisplay, sessionNameTitle } from './session-handle.js';

const handle = (display: string, superseded?: boolean) => ({
  scope: 'host' as const,
  qualifier: display.split(':')[0] ?? '',
  name: display.split(':')[1] ?? '',
  display,
  ...(superseded === undefined ? {} : { superseded }),
});

describe('sessionHandleDisplay (WSID-AREQ1)', () => {
  it('wsid_areq1_shows_display_exactly_as_sent', () => {
    expect(sessionHandleDisplay({ handle: handle('Nixos-CI-bare-001:webui-pageperf') })).toEqual({
      text: 'Nixos-CI-bare-001:webui-pageperf',
      name: 'webui-pageperf',
      qualifier: 'Nixos-CI-bare-001',
      superseded: false,
    });
  });

  it('wsid_areq1_a_child_shows_the_name_the_server_composed', () => {
    expect(sessionHandleDisplay({ handle: handle('m1:planner.2') })?.text).toBe('m1:planner.2');
  });

  it('wsid_areq1_superseded_is_carried_and_defaults_to_false', () => {
    expect(sessionHandleDisplay({ handle: handle('m1:a', true) })?.superseded).toBe(true);
    expect(sessionHandleDisplay({ handle: handle('m1:a', false) })?.superseded).toBe(false);
  });

  it('wsid_areq1_no_handle_means_no_handle_and_never_the_session_id', () => {
    expect(sessionHandleDisplay({ id: 'abc' } as { handle?: undefined })).toBeUndefined();
    expect(sessionHandleDisplay({ handle: undefined })).toBeUndefined();
    expect(sessionHandleDisplay({ handle: null })).toBeUndefined();
    expect(sessionHandleDisplay(undefined)).toBeUndefined();
    expect(sessionHandleDisplay({ handle: { display: '  ' } })).toBeUndefined();
  });
});

describe('sessionNameTitle (SH-AREQ6, operator 2026-11-30)', () => {
  const shown = (display: string, superseded?: boolean) =>
    sessionHandleDisplay({ handle: handle(display, superseded) });

  it('sh_areq6_the_sidebar_shows_the_name_and_wide_surfaces_the_full_handle', () => {
    const named = shown('nixos-ci-bare-003:session-handles@agent-upgrades');
    expect(sessionNameTitle(named, 'Fix it', 'name')).toBe('session-handles@agent-upgrades');
    expect(sessionNameTitle(named, 'Fix it', 'full')).toBe(
      'nixos-ci-bare-003:session-handles@agent-upgrades',
    );
  });

  it('sh_areq6_no_handle_or_a_superseded_one_keeps_the_title', () => {
    expect(sessionNameTitle(undefined, 'Fix it', 'name')).toBe('Fix it');
    expect(sessionNameTitle(shown('m1:a', true), 'Fix it', 'full')).toBe('Fix it');
  });

  it('sh_areq6_name_and_qualifier_fall_back_to_the_display', () => {
    const old = sessionHandleDisplay({ handle: { display: 'm1:w@mgr' } });
    expect(old?.name).toBe('w@mgr');
    expect(old?.qualifier).toBe('m1');
  });
});
