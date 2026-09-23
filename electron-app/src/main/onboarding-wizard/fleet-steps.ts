/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The decisions behind Fleet-Connect M6's two wizard steps, separated from the
 * components that render them.
 *
 * Kept as plain functions rather than living inside the `.tsx` screens for two
 * reasons. They are the part that can be WRONG — which toggles to show, what to
 * say about an enrollment, which requests to issue — while the JSX around them
 * is layout. And the Electron unit-test project runs `.test.ts` with no DOM, so
 * logic buried in a component could only be tested by adding a rendering stack
 * to test statements that never needed one.
 */

import type { ModeStatusBody, PlatformConnectionBody, ResidentModesBody } from './wizard-state';

/** The hosted control plane the collapsed server selector defaults to. */
export const DEFAULT_SERVER = 'agent-harbor.com';

/** Shown under a disabled toggle when the server offered no reason. */
export const UNAVAILABLE_FALLBACK = 'Not available on this system';

export const MODE_LABELS = {
  autostart: 'Start Agent Harbor automatically when this computer starts',
  // User-Onboarding.md makes this wording normative: the user is the actor,
  // the owner-only scope is named in the same breath, and the mechanism
  // (enrollment, executors, QUIC) is never surfaced. It is NOT "allow remote
  // control of this machine".
  acceptRemoteTasks: 'Let me start tasks on this computer from anywhere',
} as const;

export const MODE_HELP = {
  autostart: 'With this off, every `ah` command still starts it on demand.',
  acceptRemoteTasks:
    'Only you can start tasks here. Turning this off keeps everything else working.',
} as const;

export type OnboardingMode = keyof typeof MODE_LABELS;

/** The wire name each toggle posts to `POST /api/onboard/modes`. */
export const MODE_WIRE_NAME: Record<OnboardingMode, string> = {
  autostart: 'autostart',
  acceptRemoteTasks: 'accept-remote-tasks',
};

/**
 * What the user is told about the fleet.
 *
 * `connecting` reads as progress, not a warning: onboarding does not block on
 * the background enrollment, and the main window's connection indicator takes
 * it from here. `denied` is reported plainly as an answer rather than a
 * failure, because retrying will not change it.
 */
export function enrollmentMessage(connection: PlatformConnectionBody | undefined): string | null {
  if (!connection?.signedIn) return null;
  if (connection.summary) return connection.summary;
  switch (connection.enrollmentState) {
    case 'connecting':
      return 'Signed in. This machine is joining your fleet in the background.';
    case 'none':
      return 'Signed in.';
    default:
      return null;
  }
}

/** The detail line under a toggle: its help when usable, its reason when not. */
export function modeDetail(mode: OnboardingMode, status: ModeStatusBody | undefined): string {
  if (status?.available) return MODE_HELP[mode];
  return status?.reason ?? UNAVAILABLE_FALLBACK;
}

/**
 * Whether a toggle starts checked.
 *
 * Both modes are recommended, so both default ON — but never a mode that
 * cannot be acted on, which would show a machine as opting into something it
 * is about to refuse.
 */
export function defaultChecked(status: ModeStatusBody | undefined): boolean {
  return status?.available ?? false;
}

/**
 * The requests the run-modes step issues on Continue.
 *
 * Exactly one per toggle the user could actually answer, and none for a toggle
 * that rendered disabled: that one was never theirs to decide, and the server
 * would only refuse it back.
 */
export function modesToPost(
  modes: ResidentModesBody | undefined,
  answers: Record<OnboardingMode, boolean>,
): Array<{ mode: string; enabled: boolean }> {
  const out: Array<{ mode: string; enabled: boolean }> = [];
  if (modes?.autostart.available) {
    out.push({ mode: MODE_WIRE_NAME.autostart, enabled: answers.autostart });
  }
  if (modes?.acceptRemoteTasks.available) {
    out.push({
      mode: MODE_WIRE_NAME.acceptRemoteTasks,
      enabled: answers.acceptRemoteTasks,
    });
  }
  return out;
}

/**
 * Whether the run-modes step has anything to ask.
 *
 * Skipped only when BOTH toggles would be unavailable, never because one is.
 */
export function runModesStepHasAQuestion(modes: ResidentModesBody | undefined): boolean {
  return (modes?.autostart.available ?? false) || (modes?.acceptRemoteTasks.available ?? false);
}

/**
 * Whether the Linux lingering note belongs under a toggle.
 *
 * Enabling lingering is a system-level policy change Agent Harbor never makes
 * on the user's behalf, so the command is shown as copyable text instead.
 */
export function showsLingerNote(status: ModeStatusBody | undefined): boolean {
  return !status?.available && (status?.reason?.toLowerCase().includes('linger') ?? false);
}

export const LINGER_COMMAND = 'loginctl enable-linger $USER';
