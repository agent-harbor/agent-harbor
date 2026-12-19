/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A once-a-second countdown, for a sign-in throttle's wait
 * (`specs/WebUI-PRD.md`, WSIGN-AREQ2: "Too many attempts. Try again in N s.",
 * counting down to zero). It is the sign-in page's only timer, and it stops at
 * zero and when the owner is disposed, so nothing on the page runs forever.
 */

import { createSignal, onCleanup } from 'solid-js';
import { format } from '@agent-harbor/webui-shared/l10n';

import { THROTTLED_PASSWORD_UNCHANGED, throttleEndsAt, throttledMessage } from './password-sign-in';

/**
 * A countdown owned by the current reactive owner. `start(n)` begins at `n`
 * seconds; at zero it stops and calls `onDone`. `seconds()` is what is left.
 */
export function createCountdown(onDone: () => void) {
  const [seconds, setSeconds] = createSignal(0);
  let timer: ReturnType<typeof setInterval> | undefined;
  const stop = () => {
    clearInterval(timer);
    timer = undefined;
  };
  const start = (from: number) => {
    stop();
    setSeconds(Math.max(Math.ceil(from), 0));
    if (seconds() === 0) {
      onDone();
      return;
    }
    timer = setInterval(() => {
      const next = Math.max(seconds() - 1, 0);
      setSeconds(next);
      if (next === 0) {
        stop();
        onDone();
      }
    }, 1000);
  };
  onCleanup(stop);
  return { seconds, start, stop };
}

/** The throttled message both sign-in pages show, with its second line. */
export interface ThrottleNotice {
  tone: 'error';
  text: string;
  detail: string;
}

/**
 * A sign-in throttle's wait (WSIGN-AREQ2): the countdown, the local time it
 * ends when it is a minute or more (fixed when the wait starts, so it does not
 * drift as the seconds count down), and the message the page shows meanwhile:
 * "Too many attempts. Try again in N s[, until HH:MM]." over "Your password
 * was not changed.". `notice()` is `null` once the wait is over.
 */
export function createThrottleWait(onDone: () => void) {
  const countdown = createCountdown(onDone);
  const [until, setUntil] = createSignal<string | undefined>();
  const start = (seconds: number, now: Date = new Date()) => {
    setUntil(throttleEndsAt(seconds, now));
    countdown.start(seconds);
  };
  const notice = (): ThrottleNotice | null =>
    countdown.seconds() > 0
      ? {
          tone: 'error',
          text: throttledMessage(countdown.seconds(), until()),
          detail: format(THROTTLED_PASSWORD_UNCHANGED),
        }
      : null;
  return { seconds: countdown.seconds, start, notice };
}
