/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fleet-Connect M6: the decisions behind the two new wizard steps.
 *
 * These assert the logic the screens render, not the JSX: which toggles are
 * offered, what is said about an enrollment, which requests go out, and — the
 * anti-requirement M6 states outright — that no enrollment implementation
 * detail can reach the user through any of it.
 */

import { expect, test } from '@playwright/test';

import {
  DEFAULT_SERVER,
  LINGER_COMMAND,
  MODE_LABELS,
  defaultChecked,
  enrollmentMessage,
  modeDetail,
  modesToPost,
  runModesStepHasAQuestion,
  showsLingerNote,
} from '../fleet-steps';
import type { ModeStatusBody, PlatformConnectionBody, ResidentModesBody } from '../wizard-state';

const available = (enabled = false): ModeStatusBody => ({ enabled, available: true });
const unavailable = (reason: string): ModeStatusBody => ({
  enabled: false,
  available: false,
  reason,
});

function modes(autostart: ModeStatusBody, acceptRemoteTasks: ModeStatusBody): ResidentModesBody {
  return {
    autostart,
    acceptRemoteTasks,
    quickLaunchShortcuts: unavailable('Not available in this installation'),
    alwaysOnVoice: unavailable('Not available in this installation'),
  };
}

function connection(
  state: PlatformConnectionBody['enrollmentState'],
  extra: Partial<PlatformConnectionBody> = {},
): PlatformConnectionBody {
  return {
    signedIn: true,
    server: DEFAULT_SERVER,
    deviceName: 'test-machine',
    enrollmentState: state,
    ...extra,
  };
}

test.describe('Fleet-Connect M6 — connect account', () => {
  test('the connect-account step never renders an executor id or bootstrap token', () => {
    // Every enrollment state, including the ones a real machine cannot be
    // pushed into on demand. Whatever the wizard would say, it must not name
    // an executor, a bootstrap token or a transport.
    const states: PlatformConnectionBody['enrollmentState'][] = [
      'connected',
      'connecting',
      'offline',
      'denied',
      'none',
    ];
    const forbidden = ['executor', 'bootstrap', 'quic', 'token', 'enroll'];

    for (const state of states) {
      const rendered = enrollmentMessage(
        connection(state, {
          // Even when the server hands back a summary and a reason, neither is
          // allowed to carry an implementation detail through to the screen.
          summary:
            state === 'denied'
              ? 'This machine cannot join the fleet: your organization does not allow it.'
              : undefined,
          reason: state === 'offline' ? 'connection refused' : undefined,
        }),
      );
      const text = (rendered ?? '').toLowerCase();
      for (const leak of forbidden) {
        expect(
          text.includes(leak),
          `the ${state} message must not mention "${leak}"; got ${rendered}`,
        ).toBe(false);
      }
    }

    // And the labels the user reads never describe the machine as remotely
    // controlled — the second toggle is about what THEY can start.
    expect(MODE_LABELS.acceptRemoteTasks).toContain('Let me start tasks');
    expect(MODE_LABELS.acceptRemoteTasks.toLowerCase()).not.toContain('remote control');
  });

  test('the wizard advances when enrollment is still connecting', () => {
    // A connecting enrollment is progress, not a warning: the step says so and
    // nothing about it is phrased as a failure the user must resolve.
    const message = enrollmentMessage(connection('connecting'));
    expect(message).toBeTruthy();
    expect(message!.toLowerCase()).not.toContain('error');
    expect(message!.toLowerCase()).not.toContain('failed');
    expect(message).toContain('background');

    // A signed-out machine has nothing to report rather than a reassuring guess.
    expect(enrollmentMessage({ ...connection('none'), signedIn: false })).toBeNull();
  });
});

test.describe('Fleet-Connect M6 — run modes', () => {
  test('the run-modes step defaults both toggles on and posts modes once', () => {
    const both = modes(available(), available());

    expect(defaultChecked(both.autostart)).toBe(true);
    expect(defaultChecked(both.acceptRemoteTasks)).toBe(true);

    // Exactly one request per toggle, and the wire names the server accepts.
    const posted = modesToPost(both, { autostart: true, acceptRemoteTasks: true });
    expect(posted).toEqual([
      { mode: 'autostart', enabled: true },
      { mode: 'accept-remote-tasks', enabled: true },
    ]);

    // Declining both is a supported answer that still issues both requests —
    // switching a mode OFF is a decision the machine has to be told about.
    const declined = modesToPost(both, { autostart: false, acceptRemoteTasks: false });
    expect(declined).toEqual([
      { mode: 'autostart', enabled: false },
      { mode: 'accept-remote-tasks', enabled: false },
    ]);
  });

  test('an unavailable run mode renders disabled with its reason', () => {
    // Not signed in: the remote-tasks toggle is shown, disabled, saying what
    // would make it work — never hidden.
    const notSignedIn = modes(available(), unavailable('Sign in to enable'));
    expect(defaultChecked(notSignedIn.acceptRemoteTasks)).toBe(false);
    expect(modeDetail('acceptRemoteTasks', notSignedIn.acceptRemoteTasks)).toBe(
      'Sign in to enable',
    );
    expect(runModesStepHasAQuestion(notSignedIn)).toBe(true);

    // Unsupported platform: the other toggle renders disabled instead.
    const unsupported = modes(unavailable('Not available on this system'), available());
    expect(defaultChecked(unsupported.autostart)).toBe(false);
    expect(modeDetail('autostart', unsupported.autostart)).toBe('Not available on this system');
    expect(runModesStepHasAQuestion(unsupported)).toBe(true);

    // A mode with no stated reason still says something useful.
    expect(modeDetail('autostart', { enabled: false, available: false })).toBeTruthy();

    // Only when BOTH are unavailable does the step disappear.
    expect(
      runModesStepHasAQuestion(modes(unavailable('a'), unavailable('b'))),
      'the step is skipped only when neither toggle can be acted on',
    ).toBe(false);

    // A disabled toggle issues no request: it was never the user's to decide.
    expect(modesToPost(notSignedIn, { autostart: true, acceptRemoteTasks: true })).toEqual([
      { mode: 'autostart', enabled: true },
    ]);
  });

  test('Linux lingering is explained as a command rather than run', () => {
    // Enabling lingering is a system-level policy change Agent Harbor never
    // makes for the user, so the toggle carries the command as copyable text.
    const lingering = unavailable(
      'Agent Harbor will start at login rather than at boot; enable lingering to change that',
    );
    expect(showsLingerNote(lingering)).toBe(true);
    expect(LINGER_COMMAND).toBe('loginctl enable-linger $USER');

    // And an ordinary unavailable reason does not get the note.
    expect(showsLingerNote(unavailable('Sign in to enable'))).toBe(false);
  });
});
