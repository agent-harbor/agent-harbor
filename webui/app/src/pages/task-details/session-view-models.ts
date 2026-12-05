/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's per-session view models (specs/WebUI-Task-Details-Page.md
 * TDP-AREQ11, TDP-AREQ26): for each session the page shows a viewer of, the
 * model of its terminal (TUI) and of its LLM traffic. The page's ViewModel
 * owns them (`createTaskDetailsPageVM`); its View only reads them
 * (WebUI-Testing-Architecture.md, "Views draw, ViewModels decide").
 *
 * The page shows more than one session at once: the focused session, and,
 * while a Manager's reframed question is shown, the Manager's fork in the
 * centre column beside the asker's viewer in the question's form. Each has
 * its own models, so each viewer's TUI and LLM views show that session's own
 * terminal and traffic, never another's.
 *
 * Lifetime:
 * - A session's model is created the first time it is asked for, and only
 *   for a session in the page's session set (`sessionIds`). Creating it opens
 *   nothing: its terminal URL is empty and its LLM view reads nothing until
 *   the view is first shown (`open`), so a session the operator never
 *   inspects opens no socket and reads no traffic. The View mounts a
 *   session's one xterm (and so its one socket) when its `terminalOpened`
 *   becomes true and keeps it, hidden, while the session stays on the page.
 * - When a session leaves the set its model is disposed (its LLM view's
 *   stream and reads stop) and the View's viewer of it unmounts, closing its
 *   xterm and socket. Nothing outlives the page: disposing the page disposes
 *   every model.
 */

import {
  createEffect,
  createMemo,
  createRoot,
  createSignal,
  getOwner,
  on,
  onCleanup,
  untrack,
  type Accessor,
} from 'solid-js';

import type { LlmTrafficServices } from '../../components/llm-traffic/llm-traffic-services';
import {
  createLlmTrafficPageVM,
  createMemoryTrafficStateStore,
  type LlmTrafficPageVM,
  type TrafficStateStore,
} from '../../viewmodel/llm-traffic-page-vm';
import type { SessionViewKind } from '../../viewmodel/reframed-question-vm';

/** A session's LLM query and selection in memory, and whether it has any of its own. */
interface LlmMemory {
  store: TrafficStateStore;
  written: boolean;
}

/** One session's terminal and LLM-traffic models. */
export interface SessionViewModel {
  readonly sessionId: string;
  /** Whether the TUI view has been shown once (the View then keeps its terminal mounted). */
  terminalOpened: Accessor<boolean>;
  /** Whether the LLM view has been shown once (it then stays mounted, and keeps reading). */
  llmOpened: Accessor<boolean>;
  /** Marks a view as shown: the TUI and LLM views are created the first time. */
  open: (view: SessionViewKind) => void;
  /** The session has no live agent: its terminal is read-only. */
  terminalEnded: Accessor<boolean>;
  /**
   * Whether the operator watches this session's terminal without typing. Kept
   * per session: the column's watch-only box shows and changes the value of
   * the session whose terminal the column shows.
   */
  watchOnly: Accessor<boolean>;
  setWatchOnly: (on: boolean) => void;
  /** What the viewer types is not sent (ended, or the operator watches only). */
  terminalReadOnly: Accessor<boolean>;
  /** The live terminal's WebSocket URL; empty until the TUI view is opened, or when recorded. */
  terminalWsUrl: Accessor<string>;
  /** An ended session's recorded terminal stream; empty while it is live. */
  terminalRecordingUrl: Accessor<string>;
  /** The session's LLM traffic (TDP-AREQ24). */
  llm: LlmTrafficPageVM;
}

export interface SessionViewModelsDeps {
  /** The page's session set: the sessions it shows a viewer of. */
  sessionIds: Accessor<readonly (string | undefined)[]>;
  /** Whether the session has no live agent (its terminal attaches as an observer). */
  ended: (sessionId: string) => boolean;
  /** Whether its terminal is the recording (its live stream ended). */
  recorded: (sessionId: string) => boolean;
  /**
   * Whether the session's terminal starts watch-only. Read once, when its
   * model is created; the operator's choice is the model's from then on.
   */
  watchOnlyDefault: (sessionId: string) => boolean;
  /** The live terminal's socket URL; empty when the client cannot build one. */
  terminalWsUrl: (sessionId: string, options: { observer: boolean }) => string;
  /** The recorded terminal's stream URL. */
  recordingUrl: (sessionId: string) => string;
  llmTraffic: LlmTrafficServices;
  /** The focused session: its LLM query and selection are the page URL's. */
  focusedSessionId: Accessor<string | undefined>;
  /** The page URL's LLM query and selection (LTV-AREQ7). */
  urlLlmState: TrafficStateStore;
}

export interface SessionViewModels {
  /**
   * The session's models, created on first use; `undefined` for a session
   * that is not in the page's session set (tracked: it follows the set).
   */
  of: (sessionId: string | undefined) => SessionViewModel | undefined;
  /** The sessions whose models exist now (a snapshot, for tests and diagnostics). */
  held: () => string[];
}

export function createSessionViewModels(deps: SessionViewModelsDeps): SessionViewModels {
  // Models are created lazily from inside the View's and the VM's
  // computations; each gets its own root so it lives as long as its session
  // stays in the set, not as long as the computation that first asked. The
  // page's owner is kept as the roots' context.
  const owner = getOwner();
  const entries = new Map<
    string,
    { model: SessionViewModel; dispose: () => void; llmMemory: LlmMemory }
  >();
  const inSet = (sessionId: string) => deps.sessionIds().includes(sessionId);

  // Each session's LLM query and selection: the focused session's are the
  // page URL's (LTV-AREQ7), any other's its own, in memory. Every write goes
  // to memory too, so a session leaving the focus keeps what it had. The
  // URL is handed over only once the focus effect below has moved the new
  // session's state into it, so a view never reads another session's.
  const [urlOwner, setUrlOwner] = createSignal(untrack(deps.focusedSessionId));
  const llmStateOf = (sessionId: string, memory: LlmMemory): TrafficStateStore => ({
    read: () => (urlOwner() === sessionId ? deps.urlLlmState.read() : memory.store.read()),
    write: (next, options) => {
      memory.store.write(next);
      memory.written = true;
      if (untrack(urlOwner) === sessionId) deps.urlLlmState.write(next, options);
    },
  });

  const create = (sessionId: string, llmMemory: LlmMemory): SessionViewModel => {
    const [terminalOpened, setTerminalOpened] = createSignal(false);
    const [llmOpened, setLlmOpened] = createSignal(false);
    const terminalEnded = createMemo(() => deps.ended(sessionId));
    const [watchOnly, setWatchOnly] = createSignal(untrack(() => deps.watchOnlyDefault(sessionId)));
    const terminalReadOnly = createMemo(() => terminalEnded() || watchOnly());
    // Built only once the TUI view is shown: a session never inspected opens
    // no socket (TDP-AREQ11).
    const terminalWsUrl = createMemo(() =>
      terminalOpened() ? deps.terminalWsUrl(sessionId, { observer: terminalReadOnly() }) : '',
    );
    // An ended session has no live terminal: the WebSocket answers 409
    // `no_live_execution`, so its recorded `/pty` stream is played instead.
    const terminalRecordingUrl = createMemo(() =>
      terminalOpened() && deps.recorded(sessionId) ? deps.recordingUrl(sessionId) : '',
    );
    const llm = createLlmTrafficPageVM(
      deps.llmTraffic,
      () => (llmOpened() ? sessionId : ''),
      llmStateOf(sessionId, llmMemory),
    );
    return {
      sessionId,
      terminalOpened,
      llmOpened,
      open: view => {
        if (view === 'terminal') setTerminalOpened(true);
        else if (view === 'raw-llm') setLlmOpened(true);
      },
      terminalEnded,
      watchOnly,
      setWatchOnly,
      terminalReadOnly,
      terminalWsUrl,
      terminalRecordingUrl,
      llm,
    };
  };

  const of = (sessionId: string | undefined): SessionViewModel | undefined => {
    if (!sessionId || !inSet(sessionId)) return undefined;
    let entry = entries.get(sessionId);
    if (!entry) {
      entry = createRoot(dispose => {
        const llmMemory: LlmMemory = { store: createMemoryTrafficStateStore(), written: false };
        return { model: create(sessionId, llmMemory), dispose, llmMemory };
      }, owner ?? undefined);
      entries.set(sessionId, entry);
    }
    return entry.model;
  };

  const disposeWhere = (drop: (sessionId: string) => boolean) => {
    for (const [sessionId, entry] of [...entries]) {
      if (!drop(sessionId)) continue;
      entries.delete(sessionId);
      entry.dispose();
    }
  };
  // A session that leaves the page's set takes its models with it.
  createEffect(() => {
    const kept = new Set(deps.sessionIds());
    disposeWhere(sessionId => !kept.has(sessionId));
  });
  onCleanup(() => disposeWhere(() => true));

  // The focus moves: the session leaving it keeps the URL's query and
  // selection in memory, and the one taking it brings its own into the URL
  // (the Manager's, focused beside its reframed question). A session with
  // none of its own starts on its own newest exchange, the filters kept: a
  // selected exchange belongs to its session.
  createEffect(
    on(
      deps.focusedSessionId,
      next => {
        const previous = untrack(urlOwner);
        if (next === previous) return;
        // The page's first session: the URL is its own (a link to an exchange).
        if (previous === undefined) {
          setUrlOwner(next);
          return;
        }
        const url = untrack(() => deps.urlLlmState.read());
        const leaving = entries.get(previous)?.llmMemory;
        if (leaving) {
          leaving.store.write(url);
          leaving.written = true;
        }
        const own = next ? entries.get(next)?.llmMemory : undefined;
        deps.urlLlmState.write(
          own?.written ? own.store.read() : { query: url.query, selected: undefined },
        );
        setUrlOwner(next);
      },
      { defer: true },
    ),
  );

  return { of, held: () => [...entries.keys()] };
}
