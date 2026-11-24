/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Which center-panel view a Task Details page opens on: the agent's native
 * terminal or the Rich Text view, the activity timeline (specs/WebUI-PRD.md,
 * "View switch (Activity ⇄ Terminal, Coding Sessions)", amended 2026-11-04;
 * the operator renamed the Activity tab "Rich Text" on 2026-11-18, the id
 * stays `activity` so stored choices still apply).
 *
 * - The Terminal is the default for a session that has one: every coding
 *   session whose agent runs under a PTY, live or ended with a recording.
 * - A session with no terminal — an ACP launch, or an ended session whose
 *   recording held no terminal output — opens on Rich Text.
 * - A click on any tab is the viewer's choice. It is kept per browser and
 *   wins over the default on every session page afterwards, except that a
 *   session with no terminal shows Rich Text for a Terminal choice.
 * - The third view, RAW LLM (`raw-llm`, TDP-AREQ24), is the session's LLM
 *   traffic in the centre column; every session can show it.
 */

export type CenterView = 'activity' | 'terminal' | 'raw-llm';

const CENTER_VIEWS: readonly string[] = ['activity', 'terminal', 'raw-llm'];

/** The `localStorage` key of the viewer's choice. */
export const CENTER_VIEW_STORAGE_KEY = 'ah.taskDetails.centerView';

/** The `Storage` surface used here, so tests can pass a fake. */
export type PreferenceStorage = Pick<Storage, 'getItem' | 'setItem'>;

/** The page's `localStorage`, or nothing where there is none (SSR) or it is blocked. */
function browserStorage(): PreferenceStorage | undefined {
  try {
    return typeof window === 'undefined' ? undefined : window.localStorage;
  } catch {
    // Accessing `localStorage` throws where site data is blocked.
    return undefined;
  }
}

/** The viewer's remembered choice, if any. Unavailable storage remembers nothing. */
export function readCenterViewPreference(
  storage: PreferenceStorage | undefined = browserStorage(),
): CenterView | null {
  try {
    const value = storage?.getItem(CENTER_VIEW_STORAGE_KEY);
    return value && CENTER_VIEWS.includes(value) ? (value as CenterView) : null;
  } catch {
    return null;
  }
}

/** Remember the viewer's choice; a storage failure only loses the memory. */
export function writeCenterViewPreference(
  view: CenterView,
  storage: PreferenceStorage | undefined = browserStorage(),
): void {
  try {
    storage?.setItem(CENTER_VIEW_STORAGE_KEY, view);
  } catch {
    /* a full or blocked storage is not the page's problem */
  }
}

/** The part of a session record that says whether its agent has a terminal. */
export interface TerminalCapableSession {
  agent?: {
    acpStdioLaunchCommand?: unknown;
    acp_stdio_launch_command?: unknown;
  } | null;
}

/**
 * Whether a session's agent runs under a PTY. An ACP launch speaks the Agent
 * Client Protocol over stdio and has no native TUI to show. `undefined` while
 * the session record is not known yet.
 */
export function sessionHasTerminal(
  session: TerminalCapableSession | null | undefined,
): boolean | undefined {
  if (!session) return undefined;
  const agent = session.agent;
  if (!agent) return true;
  return agent.acpStdioLaunchCommand == null && agent.acp_stdio_launch_command == null;
}

/**
 * The view to show, from whether the session has a terminal and the viewer's
 * choice; `null` while that is not known (the page keeps what it shows rather
 * than opening a view it may have to leave again).
 */
export function centerViewFor(input: {
  hasTerminal: boolean | undefined;
  preference: CenterView | null;
}): CenterView | null {
  if (input.hasTerminal === undefined) return null;
  // RAW LLM needs no terminal; a session without one shows GUI in its place.
  if (!input.hasTerminal) return input.preference === 'raw-llm' ? 'raw-llm' : 'activity';
  return input.preference ?? 'terminal';
}
