// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, expect, it } from 'vitest';

import { sessionHandleDisplay } from './session-handle.js';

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
