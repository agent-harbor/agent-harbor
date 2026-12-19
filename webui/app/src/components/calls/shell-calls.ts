/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shell's calls, shared with its pages: the tab's one rings ViewModel
 * (its one ring stream), the call this tab answered, and that call's
 * ViewModel, which `ActiveCall` creates and holds across pages
 * (specs/WebUI-PRD.md WCALL-AREQ4). A call's page (`/calls/{id}`,
 * WCALL-AREQ7) reads them here rather than opening a second ring stream or a
 * second event stream of the same call, and an answer from the page goes
 * through the shell's rings, so the shell's call bar and panel take the call.
 * Outside a shell with calls, there are none (`undefined`).
 */

import { createContext, useContext, type Accessor } from 'solid-js';

import type { CallVM } from '~/lib/voice/calls/call';
import type { InboxModeVM } from '~/lib/voice/calls/inbox-mode';
import type { AnsweredCall, RingsVM } from '~/lib/voice/calls/rings';

export interface ShellCalls {
  rings: RingsVM;
  /** The call this tab answered, while the shell holds it. */
  answered: Accessor<AnsweredCall | undefined>;
  /** That call's ViewModel, once `ActiveCall` created it. */
  call: Accessor<CallVM | undefined>;
  /** "Inbox by voice" (WCALL-AREQ6), when the hub's routes are there. */
  inboxMode?: InboxModeVM | undefined;
}

export const ShellCallsContext = createContext<ShellCalls>();

export function useShellCalls(): ShellCalls | undefined {
  return useContext(ShellCallsContext);
}
