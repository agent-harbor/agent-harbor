/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live-terminal (xterm.js) panel for the Task Details center column
 * (Session-Viewer-UI-Extensions M8).
 *
 * Output reuses the session's raw PTY stream: the bidirectional
 * `GET /api/v1/sessions/{id}/terminal` WebSocket streams `PtyData`/`PtyResize`
 * frames (backlog first, then live) which are decoded and written into the
 * xterm buffer. Keystrokes typed into the terminal are forwarded back over the
 * same socket as base64 `input` frames — unless the panel is read-only
 * (observer mode or a finished/recorded session), in which case input is never
 * sent (the server also drops it defensively).
 *
 * The panel never resizes the shared agent PTY to fit the browser: it reports
 * the agent's fixed grid (cols×rows) upward via `onGrid` so the surrounding
 * column layout can adapt (see {@link ../../lib/terminal-layout}).
 *
 * A session that has ended has no live terminal to attach to: the WebSocket
 * answers `409 no_live_execution` ("the session has ended; use the recording
 * replay endpoints", specs/REST-Service/API.md § "Attach Session Terminal").
 * For it the caller passes `recordingUrl` — the session's
 * `GET /api/v1/sessions/{id}/pty` SSE stream, which for an ended session
 * replays the terminal from its `recording.ahr` and then ends — and the panel
 * plays that back instead of dialling the WebSocket.
 *
 * The terminal bridge (specs/WebUI-PRD.md, "Terminal bridge decisions"): the
 * socket opens with a `hello` frame naming the mode the server granted — a
 * `mode=auto` attachment of a viewer who may only watch is read-only, and the
 * panel then shows why and sends nothing — followed by a screen snapshot
 * (screen, scrollback, cursor, modes), so a terminal attached late, or
 * reconnected, paints exactly what the agent shows. Keys, pastes (bracketed
 * when the agent enabled it) and focus reports are xterm.js's own encoding of
 * the modes the snapshot restored. The terminal takes focus when it opens
 * interactive.
 *
 * Predictive local echo (specs/WebUI-PRD.md, "Live Terminal: Predictive Local
 * Echo"): over a slow link a live, writable panel draws typed characters dim
 * before the agent echoes them. Every server chunk is reconciled with the
 * prediction before it is written, so the agent's bytes stay the record of the
 * screen. It is on by default and toggled per viewer; the choice is kept in
 * this browser only. Recordings, read-only and observer views never predict.
 *
 * The view opens on the latest state, never as an animation (TDP-AREQ7,
 * operator amendment 2026-11-21): the backlog — the `/pty` replay, or what the
 * socket sends first — is written into the terminal while it is hidden, and
 * the latest keyframe with the output after it (`loadLatest`) is painted over
 * it, read-only, at once. Once the terminal has caught up to that painting
 * (by PTY byte offset) or the stream ended, the painting goes and the real,
 * interactive terminal shows: the same size, the same screen. Without
 * keyframes the terminal shows once the backlog has drained. The history is
 * reached through the timeline's scrub, never replayed in front of the viewer.
 */

import { Present } from '@agent-harbor/webui-shared/components/common/Present';
import {
  Show,
  createEffect,
  createSignal,
  getOwner,
  on,
  onCleanup,
  onMount,
  runWithOwner,
  type JSX,
} from 'solid-js';
import { isServer } from 'solid-js/web';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import type { LinkSpan, LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import {
  momentEndOffset,
  type TerminalAtMoment,
} from '@agent-harbor/webui-shared/lib/terminal-keyframes';
import { createViewerReporter } from '@agent-harbor/webui-shared/lib/terminal-viewer';
import type {
  BufferLike,
  BufferLineLike,
  CellRange,
} from '@agent-harbor/webui-shared/lib/terminal-buffer-text';
import {
  TerminalAnchorTracker,
  terminalGridLinksForBufferLine,
  terminalTextLinksOnRow,
  type TerminalTextSpan,
} from '@agent-harbor/webui-shared/lib/terminal-links';
import {
  LocalEchoPredictor,
  type LocalEchoCursor,
} from '@agent-harbor/webui-shared/lib/terminal-local-echo';

import { createCatchUpGate, type CatchUpGate } from '../../lib/terminal-catch-up';
import { disposeTerminal } from '../../lib/terminal-dispose';
import { TERMINAL_FONT_PX, viewerGridForPane } from '../../lib/terminal-layout';
import {
  followTerminalTheme,
  terminalThemeColors,
  type TerminalThemeColors,
} from '../../lib/terminal-theme';
import {
  describeTerminalLink,
  type ResolvedTerminalLink,
  type TerminalLinkResolver,
} from '../../lib/terminal-smart-links';
import { TerminalLinksMenu, type TerminalLinksMenuItem } from './TerminalLinksMenu';
import { TerminalSeekPreview } from './TerminalSeekPreview';

// NOTE: `@xterm/xterm` is a CommonJS package and must never be evaluated
// during SSR (a top-level named import breaks the SSR module runner). It is
// imported dynamically inside `onMount` (client-only) below,
// so this module is SSR-safe and the route it lives in renders on the server.

export interface TerminalGridSize {
  cols: number;
  rows: number;
}

/** A 1-based buffer cell position (xterm's `IBufferCellPosition`). */
interface XtermBufferCellPosition {
  x: number;
  y: number;
}

/** A clickable link registered with xterm's link provider (`ILink`). */
interface XtermLink {
  range: { start: XtermBufferCellPosition; end: XtermBufferCellPosition };
  text: string;
  decorations?: { pointerCursor: boolean; underline: boolean };
  activate(event: MouseEvent, text: string): void;
  hover?(event: MouseEvent, text: string): void;
  leave?(event: MouseEvent, text: string): void;
}

/** xterm `ILinkProvider`: asked to provide links for one absolute buffer line. */
interface XtermLinkProvider {
  provideLinks(bufferLineNumber: number, callback: (links: XtermLink[] | undefined) => void): void;
}

/** Minimal xterm.js Terminal surface used by this panel. */
interface TerminalInstance {
  write(data: string | Uint8Array, callback?: () => void): void;
  resize(cols: number, rows: number): void;
  onData(handler: (data: string) => void): void;
  /** Give the terminal keyboard focus; present on real xterm. */
  focus?(): void;
  /** Give the keyboard focus back; present on real xterm. */
  blur?(): void;
  open(container: HTMLElement): void;
  dispose(): void;
  /** Registers a link provider; present on real xterm (absent in test mocks). */
  registerLinkProvider?(provider: XtermLinkProvider): { dispose(): void };
  /**
   * The active buffer (main or alternate screen): the cursor's absolute line
   * for the anchor tracker, and the rows the smart links read.
   */
  buffer?: {
    active: {
      baseY: number;
      cursorY: number;
      cursorX?: number;
      viewportY?: number;
    } & Partial<BufferLike>;
  };
  /** Visible rows; present on real xterm. */
  rows?: number;
  /** Visible columns; present on real xterm. */
  cols?: number;
  /** Live options (the theme follows the page's); present on real xterm. */
  options?: { theme?: Partial<TerminalThemeColors> };
}

/** Minimal `EventSource` surface for the recorded-terminal playback. */
export interface RecordingEventSource {
  close(): void;
  addEventListener(type: 'pty', handler: (event: { data: string }) => void): void;
  addEventListener(type: 'error', handler: () => void): void;
}

/** Minimal socket surface so tests can inject a fake without a real WebSocket. */
export interface TerminalSocket {
  send(data: string): void;
  close(): void;
  addEventListener(type: 'message', handler: (event: { data: string }) => void): void;
  addEventListener(type: 'open' | 'close' | 'error', handler: () => void): void;
}

export interface TerminalPanelProps {
  sessionId: string;
  /** Absolute `ws(s)://` URL for the terminal WebSocket. */
  wsUrl: string;
  /** Read-only observer: never forward keystrokes. */
  readOnly?: boolean;
  /**
   * Why this terminal is read-only, shown to the user (Fleet-Connect M12).
   *
   * Without it a viewer meets a terminal that silently swallows every
   * keystroke, which reads as broken rather than as restricted. The panel is
   * read-only for a reason the caller knows — usually a missing
   * `executor.attach_terminal` — and saying so is the difference between "you
   * may watch this" and "this is not working".
   */
  readOnlyReason?: string;
  initialCols?: number;
  initialRows?: number;
  /** Reports the agent's fixed grid so the column layout can adapt. */
  onGrid?: (grid: TerminalGridSize) => void;
  /**
   * Reports this viewer's size: the whole cells the pane holds at the fixed font.
   * The terminal sizing work sizes the agent's pty as the minimum over the active
   * viewers; the panel never resizes the pty itself (TDP-AREQ10).
   */
  onViewerSize?: (size: TerminalGridSize) => void;
  /**
   * Whether the terminal takes input (default true). A warm page (TDP-AREQ1) keeps
   * its terminal attached so switching to it shows a live screen at once, but the
   * terminal only follows: no keystroke is forwarded and it takes no focus. Turning
   * this on enables input on the same terminal and socket.
   */
  inputEnabled?: boolean;
  /**
   * Whether the terminal takes the focus when it shows (default true). Off for
   * a terminal shown beside a form that holds the focus (the Manager's, beside
   * a reframed question, TDP-AREQ26): it takes input once the operator clicks
   * into it.
   */
  autoFocus?: boolean;
  class?: string;
  /** Test seam: build the socket (defaults to a real `WebSocket`). */
  createSocket?: (url: string) => TerminalSocket;
  /**
   * The session's `/pty` SSE URL, for a session that has ended. When set, the
   * panel plays the recorded terminal from it and never opens `wsUrl`.
   */
  recordingUrl?: string;
  /** Test seam: build the playback source (defaults to a real `EventSource`). */
  createEventSource?: (url: string) => RecordingEventSource;
  /**
   * Terminal-source (`SPAN_TERMINAL`) link spans the executor emitted for this
   * session over the `/events` stream. The panel overlays them onto the xterm
   * grid by `anchor_byte`; it never detects paths itself (FM4 / M8 deferral).
   */
  spans?: LinkSpan[];
  /**
   * The stage's marks on logical lines of the agent's terminal, placed on
   * the grid by the text of the line (`IdentifierSpans` of the terminal
   * source). Preferred over `spans` for a batch that has both, because the
   * text names the line wherever the terminal put it.
   */
  textSpans?: TerminalTextSpan[];
  /**
   * Opens a resolved file link in the files/diff sidebar. Reuses the M6
   * sidebar-open path (the same `createFileLinkOpener` handler the activity
   * timeline uses); called when a clickable terminal range is activated.
   */
  onOpenFileLink?: (target: LinkTarget) => void;
  /**
   * Called when a recording played back to its end without one byte of
   * terminal output: the session has no terminal to show, and the page shows
   * Activity instead.
   */
  onRecordingWithoutTerminal?: () => void;
  /**
   * Smart links (specs/WebUI-Terminal-Links.md): resolves the session ids,
   * session names, paths and URLs of a hovered row. Without it the terminal
   * shows only the executor spans above.
   */
  linkResolver?: TerminalLinkResolver;
  /** Switch the page to another session (a session link was followed). */
  onOpenSession?: (sessionId: string) => void;
  /** A session link is hovered: warm that session so switching is instant. */
  onWarmSession?: (sessionId: string) => void;
  /** Open a URL; a new tab without opener or referrer by default. */
  onOpenUrl?: (url: string) => void;
  /**
   * The terminal's latest state (the keyframe client at the latest moment):
   * painted at once while the backlog is written hidden underneath. Undefined
   * when the recording has no output; a rejection (no keyframes, an old
   * server) shows the terminal once the backlog has drained.
   */
  loadLatest?: () => Promise<TerminalAtMoment | undefined>;
}

/**
 * The line a recording's playback ends with. The cursor is hidden after it:
 * nobody types into a recording (VIEW-6).
 */
const END_OF_RECORDING = '\r\n\x1b[2m[end of recording]\x1b[0m\r\n\x1b[?25l';

/**
 * The strip's tones: neutral (ended), warning (watch only), error
 * (disconnected). The neutral one is a note on the section's own surface, not
 * a recessed field that reads as an input.
 */
const STRIP_TONE = {
  neutral: 'border border-bdr bg-surface-section text-secondary',
  warning: 'border border-status-warning/40 bg-status-warning-bg text-status-warning-text',
  error: 'border border-status-error/40 bg-status-error-bg text-status-error-text',
} as const;

/**
 * Each tone's leading icon (VIEW-8): a stop square for an ended session, an
 * eye for watching only, a warning sign for a dropped connection.
 */
const STRIP_ICON: Record<keyof typeof STRIP_TONE, JSX.Element> = {
  get neutral() {
    return <rect x="6" y="6" width="12" height="12" rx="2" />;
  },
  get warning() {
    return (
      <>
        <path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z" />
        <circle cx="12" cy="12" r="3" />
      </>
    );
  },
  get error() {
    return (
      <>
        <path d="M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z" />
        <path d="M12 9v4M12 17h.01" />
      </>
    );
  },
};

/**
 * The event a terminal dispatches (bubbling, from its frame) when its leave
 * key is pressed, so whatever holds it (a question's embedded view, later the
 * centre column) moves the focus out. xterm.js takes Esc and Tab for the
 * agent and stops them, so without a key of its own a terminal is left only
 * with the pointer.
 */
export const TERMINAL_LEAVE_EVENT = 'ah-terminal-leave';

/**
 * The single "leave the terminal" key, read in the capture phase before
 * xterm.js sees it, like the link-list chord. None is bound yet: ux-home is
 * proposing Ctrl+] to the operator (2026-12-01), and until a key is approved
 * a terminal is left with a click outside it. Binding the key is a change
 * here and nowhere else.
 */
export function isTerminalLeaveKey(_event: KeyboardEvent): boolean {
  return false;
}

/** The chord that opens the link list (TLINK-AREQ5): Ctrl+Shift+L. */
export function isLinkListChord(event: KeyboardEvent): boolean {
  return (
    event.ctrlKey &&
    event.shiftKey &&
    !event.altKey &&
    !event.metaKey &&
    // The physical key, so a non-Latin layout (where it types another letter)
    // works too.
    (event.code === 'KeyL' || event.key.toLowerCase() === 'l')
  );
}

/** Open `url` in a new tab that cannot reach back to this page. */
function openInNewTab(url: string): void {
  window.open(url, '_blank', 'noopener,noreferrer');
}

/** A cell range in the order the list shows links: top to bottom, left to right. */
function compareRanges(a: CellRange, b: CellRange): number {
  return a.start.y - b.start.y || a.start.x - b.start.x;
}

/**
 * The `hello` frame the server opens the JSON framing with: the granted mode
 * and, when read-only, why. `null` for any other frame.
 */
export function parseHelloFrame(
  frame: Record<string, unknown>,
): { readOnly: boolean; reason?: string } | null {
  if (frame['type'] !== 'hello') return null;
  const reason = typeof frame['reason'] === 'string' ? frame['reason'] : undefined;
  return { readOnly: frame['mode'] === 'ro', ...(reason ? { reason } : {}) };
}

const DEFAULT_COLS = 80;
const DEFAULT_ROWS = 24;

/** Decode a base64 string to raw bytes (PTY output is byte-accurate). */
function base64ToBytes(b64: string): Uint8Array {
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

/** Encode a UTF-8 keystroke string to base64 for the `input` frame. */
function stringToBase64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = '';
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary);
}

/** localStorage key for this browser's predictive-local-echo choice (LECHO-AREQ2). */
const LOCAL_ECHO_STORAGE_KEY = 'ah.terminal.localEcho';

/** True when no printed character sits at or after `col` on `line`. */
function nothingPrintedFrom(line: BufferLineLike | undefined, col: number): boolean {
  if (line === undefined) return true;
  for (let x = col; x < line.length; x += 1) {
    const chars = line.getCell(x)?.getChars() ?? '';
    if (chars.trim() !== '') return false;
  }
  return true;
}

/** This viewer's stored choice. On when nothing is stored or storage is unavailable. */
function readLocalEchoPreference(): boolean {
  try {
    return globalThis.localStorage?.getItem(LOCAL_ECHO_STORAGE_KEY) !== 'off';
  } catch {
    return true;
  }
}

function writeLocalEchoPreference(on: boolean): void {
  try {
    globalThis.localStorage?.setItem(LOCAL_ECHO_STORAGE_KEY, on ? 'on' : 'off');
  } catch {
    /* storage blocked: the choice lasts for this page only */
  }
}

/**
 * The session's `/pty` SSE URL, derived from its `/events` URL so it carries
 * the same base and team scoping (`getSessionEventsUrl`).
 */
export function sessionPtyUrlFromEventsUrl(eventsUrl: string): string {
  return eventsUrl.replace(/\/events(?=$|[?#])/, '/pty');
}

/**
 * Play an ended session's recorded terminal from its `/pty` SSE stream into
 * `term`. Returns the teardown.
 *
 * The stream ends after the recording; an `EventSource` would then reconnect
 * and replay it again, so the first `error` (the end of the stream, or a
 * failure) closes it for good.
 */
function playRecording(
  term: TerminalInstance,
  url: string,
  anchorTracker: TerminalAnchorTracker,
  linkDisposable: () => { dispose(): void } | undefined,
  onGrid: ((grid: TerminalGridSize) => void) | undefined,
  createEventSource?: (url: string) => RecordingEventSource,
  onEmpty?: () => void,
  gate?: CatchUpGate,
): () => void {
  let source: RecordingEventSource | null = null;
  if (createEventSource) {
    source = createEventSource(url);
  } else if (typeof EventSource !== 'undefined') {
    source = new EventSource(url) as unknown as RecordingEventSource;
  }
  let ended = false;
  let painted = false;
  // The backlog arrives in many frames; it is written in large batches, one
  // per task, rather than frame by frame.
  let batch: Uint8Array[] = [];
  let batchBytes = 0;
  let batchQueued = false;
  const flush = () => {
    batchQueued = false;
    if (batch.length === 0 || ended) return;
    const bytes = batch.length === 1 ? batch[0]! : new Uint8Array(batchBytes);
    if (batch.length > 1) {
      let at = 0;
      for (const chunk of batch) {
        bytes.set(chunk, at);
        at += chunk.length;
      }
    }
    batch = [];
    batchBytes = 0;
    anchorTracker.feed(bytes, (segment, done) => term.write(segment, done));
    gate?.wrote(bytes.length);
  };
  source?.addEventListener('pty', event => {
    let frame: Record<string, unknown>;
    try {
      frame = JSON.parse(event.data) as Record<string, unknown>;
    } catch {
      return;
    }
    if (frame['type'] === 'terminal' && typeof frame['data'] === 'string') {
      if (frame['data'].length > 0) painted = true;
      const bytes = base64ToBytes(frame['data']);
      batch.push(bytes);
      batchBytes += bytes.length;
      if (!batchQueued) {
        batchQueued = true;
        queueMicrotask(flush);
      }
    } else if (frame['type'] === 'terminal_resize') {
      flush();
      const nextCols = Number(frame['cols']);
      const nextRows = Number(frame['rows']);
      if (Number.isFinite(nextCols) && Number.isFinite(nextRows) && nextCols > 0 && nextRows > 0) {
        term.resize(nextCols, nextRows);
        onGrid?.({ cols: nextCols, rows: nextRows });
      }
    }
  });
  source?.addEventListener('error', () => {
    if (ended) return;
    flush();
    ended = true;
    source?.close();
    term.write(END_OF_RECORDING);
    gate?.end();
    if (!painted) onEmpty?.();
  });
  return () => {
    ended = true;
    try {
      source?.close();
    } catch {
      /* ignore */
    }
    try {
      linkDisposable()?.dispose();
    } catch {
      /* ignore */
    }
    disposeTerminal(term);
  };
}

export function TerminalPanel(props: TerminalPanelProps): JSX.Element {
  let container: HTMLDivElement | undefined;
  // What the server granted (`hello`): an interactive request may come back
  // read-only, for a viewer who may only watch.
  const [grantedReadOnly, setGrantedReadOnly] = createSignal<{ reason?: string } | null>(null);
  const readOnly = () => props.readOnly === true || grantedReadOnly() !== null;
  const readOnlyReason = () =>
    props.readOnly === true ? props.readOnlyReason : grantedReadOnly()?.reason;
  // The session's state as the strip at the top of the pane says it (VIEW-8,
  // VIEW-12): ended (a recording, or the agent exited) or disconnected.
  const [exited, setExited] = createSignal(false);
  const [disconnected, setDisconnected] = createSignal(false);
  const strip = (): { tone: 'neutral' | 'warning' | 'error'; text: string } | null => {
    if (props.recordingUrl)
      return { tone: 'neutral', text: format(t`Session ended: replaying the recording`) };
    if (exited()) return { tone: 'neutral', text: format(t`Session ended: the agent exited`) };
    if (disconnected())
      return { tone: 'error', text: format(t`Disconnected: reconnecting to the terminal…`) };
    // Watching only says so in words even when nobody said why (VIEW-8).
    return readOnly()
      ? {
          tone: 'warning',
          text: readOnlyReason() ?? format(t`Watching only: what you type is not sent.`),
        }
      : null;
  };
  // Nobody types into a read-only terminal or an ended one: no cursor, even
  // while it has focus (VIEW-6).
  const cursorHidden = () => readOnly() || exited() || Boolean(props.recordingUrl);
  // When the session's grid is larger than the pane, the pane scrolls, a
  // chip in the row above the grid says how much (VIEW-3), and a fade marks
  // each edge with more grid beyond it.
  const [sizeNote, setSizeNote] = createSignal<{ short: string; long: string } | null>(null);
  // Each fade stops short of the scrollbars (their thickness in px).
  const [moreBeyond, setMoreBeyond] = createSignal({
    right: false,
    bottom: false,
    barX: 0,
    barY: 0,
  });
  // This viewer's size as `COLSxROWS`, on the pane for anything that watches it.
  const [viewerSizeAttr, setViewerSizeAttr] = createSignal<string | undefined>(undefined);
  // Predictive local echo: on by default, toggled per viewer and kept in this
  // browser only (LECHO-AREQ2). The setter is wired once the terminal exists.
  const [localEchoOn, setLocalEchoOn] = createSignal(readLocalEchoPreference());
  let setLocalEchoEnabled: (on: boolean) => void = () => {};

  // Terminal links (specs/WebUI-Terminal-Links.md): the hovered link's
  // tooltip, the open menu (the keyboard list, or the files a path matches),
  // and the list's opener, set once the terminal exists.
  let frame: HTMLDivElement | undefined;
  let focusTerminal = () => {};
  const [linkTip, setLinkTip] = createSignal<{ text: string; x: number; y: number } | null>(null);
  const [linkMenu, setLinkMenu] = createSignal<{
    title: string;
    items: TerminalLinksMenuItem[];
    anchor?: { x: number; y: number };
    emptyText?: string;
  } | null>(null);
  const [openLinkList, setOpenLinkList] = createSignal<(() => Promise<void>) | null>(null);

  // The latest state painted while the terminal catches up hidden, and whether
  // the terminal shows yet (TDP-AREQ7, operator amendment 2026-11-21).
  const [latest, setLatest] = createSignal<TerminalAtMoment>();
  const [revealed, setRevealed] = createSignal(false);

  /** A pointer position relative to the panel, for the tooltip and menu. */
  const panelPoint = (event: MouseEvent | undefined): { x: number; y: number } | undefined => {
    if (!event || !frame) return undefined;
    const box = frame.getBoundingClientRect();
    return {
      x: Math.max(0, event.clientX - box.left),
      y: Math.max(0, event.clientY - box.top + 16),
    };
  };

  const showLinkTip = (link: ResolvedTerminalLink, event: MouseEvent) => {
    const point = panelPoint(event) ?? { x: 0, y: 0 };
    setLinkTip({ text: describeTerminalLink(link), ...point });
  };

  /** Follow a link (TLINK-AREQ3). It never sends input to the session (TLINK-AREQ6). */
  const followLink = (link: ResolvedTerminalLink, event?: MouseEvent) => {
    setLinkTip(null);
    const action = link.action;
    switch (action.kind) {
      case 'file': {
        if (action.targets.length === 1) {
          props.onOpenFileLink?.(action.targets[0]!);
          return;
        }
        const anchor = panelPoint(event);
        const text = link.text;
        setLinkMenu({
          title: format(
            t({
              comment: 'text is the path the terminal shows; several files match it.',
            })`Choose a file for ${text}`,
          ),
          items: action.targets.map(target => {
            const path = target.path;
            return {
              label: path,
              description: format(
                t({
                  comment: 'path is a file path in the session workspace.',
                })`Open ${path} in the sidebar`,
              ),
              choose: () => props.onOpenFileLink?.(target),
            };
          }),
          ...(anchor ? { anchor } : {}),
        });
        return;
      }
      case 'session':
        props.onOpenSession?.(action.sessionId);
        return;
      case 'url':
        (props.onOpenUrl ?? openInNewTab)(action.url);
        return;
    }
  };

  const closeLinkMenu = () => {
    setLinkMenu(null);
    focusTerminal();
  };

  // Ctrl+Shift+L opens the link list. Taken in the capture phase, before
  // xterm.js's own input element sees the key, so it is never sent to the
  // agent; Ctrl+L alone still is (TLINK-AREQ5).
  //
  // The terminal frame's own keys are all read here, in one place: the link
  // list's chord and the leave key (`isTerminalLeaveKey`, none bound yet).
  const onFrameKey = (event: KeyboardEvent) => {
    if (isLinkListChord(event)) {
      event.preventDefault();
      event.stopPropagation();
      void openLinkList()?.();
      return;
    }
    if (isTerminalLeaveKey(event)) {
      event.preventDefault();
      event.stopPropagation();
      frame?.dispatchEvent(new CustomEvent(TERMINAL_LEAVE_EVENT, { bubbles: true }));
    }
  };

  onMount(() => {
    // The async setup below runs after the owner is gone; effects it creates run under this one.
    const owner = getOwner();
    if (isServer || container === undefined) return;

    // Capture phase: the chord is seen before xterm.js's input element.
    frame?.addEventListener('keydown', onFrameKey, true);
    onCleanup(() => frame?.removeEventListener('keydown', onFrameKey, true));

    const cols = props.initialCols ?? DEFAULT_COLS;
    const rows = props.initialRows ?? DEFAULT_ROWS;

    // Report the agent's fixed grid immediately so the column can size itself
    // before any resize frame arrives.
    props.onGrid?.({ cols, rows });

    let disposed = false;
    let cleanup = () => {};
    let stopTheme = () => {};

    // Until it has caught up, the terminal writes hidden. `drain` waits for
    // xterm to parse what was written; `onRevealed` runs at the swap.
    let drainTerminal: (done: () => void) => void = done => done();
    // Set once the terminal exists: the session's grid changed.
    let gridChanged = () => {};
    let onRevealed = () => {};
    const gate = createCatchUpGate({
      reveal: () => {
        setRevealed(true);
        onRevealed();
      },
      drain: done => drainTerminal(done),
      untilEnd: props.recordingUrl !== undefined && props.recordingUrl !== '',
    });
    onCleanup(() => gate.dispose());
    // Asked at once, in parallel with loading the terminal.
    const loadLatest = props.loadLatest;
    if (loadLatest) {
      loadLatest().then(
        moment => {
          if (disposed) return;
          if (!moment) return gate.target(0);
          if (!gate.revealed()) setLatest(moment);
          gate.target(momentEndOffset(moment));
        },
        () => gate.target(null),
      );
    } else gate.target(null);

    void (async () => {
      // Dynamic (client-only) imports keep this SSR-safe (xterm is CJS). The
      // interop handles both `{ Terminal }` (bundled ESM) and `{ default }`
      // (raw CJS namespace) shapes.
      const xtermMod = await import('@xterm/xterm');
      // Client-only CSS side-effect (mocked out under vitest).
      await import('@xterm/xterm/css/xterm.css').catch(() => undefined);
      const host = container;
      if (disposed || host === undefined) return;

      const anyXterm = xtermMod as unknown as { Terminal?: unknown; default?: unknown };
      const TerminalCtor = (anyXterm.Terminal ??
        (anyXterm.default as { Terminal?: unknown } | undefined)?.Terminal ??
        anyXterm.default) as new (options: Record<string, unknown>) => TerminalInstance;

      const term = new TerminalCtor({
        cols,
        rows,
        convertEol: false,
        // No blinking cursor: while any CSS animation runs, Chromium defers the
        // socket's message and xterm's render to the next frame, adding about
        // 25 ms to every echo (specs/WebUI-Terminal-Size.md, TSIZE-AREQ8).
        cursorBlink: false,
        disableStdin: props.readOnly === true,
        cursorInactiveStyle: 'outline',
        fontFamily:
          'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, "Liberation Mono", monospace',
        fontSize: TERMINAL_FONT_PX,
        theme: terminalThemeColors({ hideCursor: cursorHidden() }),
      });
      term.open(host);
      stopTheme = followTerminalTheme(term, cursorHidden);
      // Granted read-only by the server, or the agent exited: the cursor goes
      // (VIEW-6), and so does the focus, whose edge says keys reach the agent
      // (VIEW-7).
      runWithOwner(owner, () =>
        createEffect(
          on(
            cursorHidden,
            hidden => {
              if (term.options) term.options.theme = terminalThemeColors({ hideCursor: hidden });
              if (readOnly()) term.blur?.();
            },
            { defer: true },
          ),
        ),
      );
      drainTerminal = done => term.write('', done);

      // TDP-AREQ10: the pane takes the place of the activity column, so a sidebar
      // opening or closing changes its width. The font stays fixed (the browser does
      // not scale it, like a real terminal); the panel counts the whole cells its
      // pane holds and reports that as this viewer's size. The agent's pty is sized
      // by the terminal sizing work (the minimum over the active viewers), never
      // from here. A pane with no size (hidden, a warm page) reports nothing.
      // The one measurement of this viewer's grid: what the pane and the
      // session's viewer report (below) both use.
      const measurePane = () => {
        const gridCols = term.cols;
        const gridRows = term.rows;
        const screenEl = host.querySelector<HTMLElement>('.xterm-screen');
        if (!gridCols || !gridRows || !screenEl) return null;
        if (!(screenEl.offsetWidth > 0) || !(screenEl.offsetHeight > 0)) return null;
        const style = getComputedStyle(host);
        const padding = (a: string, b: string) => (parseFloat(a) || 0) + (parseFloat(b) || 0);
        return viewerGridForPane({
          widthPx: host.clientWidth - padding(style.paddingLeft, style.paddingRight),
          heightPx: host.clientHeight - padding(style.paddingTop, style.paddingBottom),
          cellWidthPx: screenEl.offsetWidth / gridCols,
          cellHeightPx: screenEl.offsetHeight / gridRows,
        });
      };
      // Set once the live socket's viewer report exists (a recording has none).
      let paneResized = () => {};
      let lastViewerSize = '';
      // VIEW-3: a grid larger than the pane scrolls; the chip says how much,
      // and a fade marks each edge the grid continues past.
      const updateMoreBeyond = () => {
        const next = {
          right: host.scrollWidth - host.clientWidth - host.scrollLeft > 1,
          bottom: host.scrollHeight - host.clientHeight - host.scrollTop > 1,
          barX: Math.max(0, host.offsetWidth - host.clientWidth),
          barY: Math.max(0, host.offsetHeight - host.clientHeight),
        };
        const shown = moreBeyond();
        if (
          shown.right !== next.right ||
          shown.bottom !== next.bottom ||
          shown.barX !== next.barX ||
          shown.barY !== next.barY
        )
          setMoreBeyond(next);
      };
      host.addEventListener('scroll', updateMoreBeyond, { passive: true });
      let lastSizeNote = '';
      const updateSizeNote = () => {
        updateMoreBeyond();
        const size = measurePane();
        const gridCols = term.cols;
        const gridRows = term.rows;
        if (!(size && gridCols && gridRows && (gridCols > size.cols || gridRows > size.rows))) {
          lastSizeNote = '';
          setSizeNote(null);
          return;
        }
        const shownCols = Math.min(size.cols, gridCols);
        const shownRows = Math.min(size.rows, gridRows);
        const key = `${gridCols}x${gridRows}/${shownCols}x${shownRows}`;
        if (key === lastSizeNote) return;
        lastSizeNote = key;
        setSizeNote({
          short: format(
            t({
              comment:
                'Terminal sizes in columns × rows: the session grid, then the part this view shows.',
            })`${gridCols} × ${gridRows} · showing ${shownCols} × ${shownRows}`,
          ),
          long: format(
            t({
              comment:
                'Terminal sizes in columns × rows: the session grid, then the part this view shows.',
            })`Session is ${gridCols} × ${gridRows}; this view shows ${shownCols} × ${shownRows}. Scroll for the rest.`,
          ),
        });
      };
      let noteFrame = 0;
      gridChanged = () => {
        cancelAnimationFrame(noteFrame);
        noteFrame = requestAnimationFrame(updateSizeNote);
      };
      const stopNoteFrame = stopTheme;
      stopTheme = () => {
        cancelAnimationFrame(noteFrame);
        stopNoteFrame();
      };
      const reportViewerSize = () => {
        updateSizeNote();
        const size = measurePane();
        if (!size) return;
        const key = `${size.cols}x${size.rows}`;
        if (key === lastViewerSize) return;
        lastViewerSize = key;
        setViewerSizeAttr(key);
        props.onViewerSize?.(size);
      };
      let fitObserver: ResizeObserver | undefined;
      // The pending resize frame: cancelled on dispose so it cannot report after the viewer is gone.
      let fitFrame = 0;
      if (typeof ResizeObserver !== 'undefined') {
        fitObserver = new ResizeObserver(() => {
          cancelAnimationFrame(fitFrame);
          fitFrame = requestAnimationFrame(() => {
            reportViewerSize();
            paneResized();
          });
        });
        fitObserver.observe(host);
      }
      // An interactive terminal is ready to type into as soon as it shows
      // (a hidden one cannot take focus: again at the swap).
      const focusIfInteractive = () => {
        if (!readOnly() && props.inputEnabled !== false && props.autoFocus !== false)
          term.focus?.();
      };
      focusIfInteractive();
      onRevealed = focusIfInteractive;

      // FM4: track the correspondence between PTY byte offsets (`anchor_byte`)
      // and xterm absolute buffer lines from the same byte stream xterm renders,
      // so executor-emitted terminal link spans map onto the live grid by
      // `anchor_byte` (robust across wrap/scroll).
      const anchorTracker = new TerminalAnchorTracker(() => {
        const active = term.buffer?.active;
        return active ? active.baseY + active.cursorY : 0;
      });

      // Every write to the live terminal goes through here, so the panel knows
      // when xterm is still parsing. The cursor it reads is only current once
      // the queue has drained.
      let pendingWrites = 0;
      const writeLive = (data: string | Uint8Array, done?: () => void) => {
        pendingWrites += 1;
        term.write(data, () => {
          pendingWrites -= 1;
          done?.();
        });
      };

      // Where the cursor is, for the predictor. It predicts only at the end of
      // the line's text, with no write still pending (LECHO-AREQ4): a mid-line
      // or repainting cursor could be moved by the server's own bytes.
      const echoCursor = (): LocalEchoCursor => {
        const active = term.buffer?.active;
        const col = active?.cursorX ?? 0;
        const row = active ? active.baseY + active.cursorY : 0;
        return {
          col,
          cols: term.cols ?? cols,
          atLineEnd: pendingWrites === 0 && nothingPrintedFrom(active?.getLine?.(row), col),
        };
      };

      // The links overlay (specs/WebUI-Terminal-Links.md). Two sources feed
      // one provider: the executor's terminal link spans (FM4), positioned by
      // `anchor_byte`, and — when the page supplies a resolver — the smart
      // links the resolver finds in the row's own text, which never cover a
      // span. Links are only ever an overlay: nothing here writes to the
      // terminal (TLINK-AREQ8). Real xterm exposes `registerLinkProvider`;
      // test mocks may not.
      const spanLinksOn = (absoluteLine: number): ResolvedTerminalLink[] => {
        const placedByPosition: ResolvedTerminalLink[] = terminalGridLinksForBufferLine(
          props.spans ?? [],
          absoluteLine,
          anchorByte => anchorTracker.lineFor(anchorByte),
        ).map(link => ({
          range: {
            start: { x: link.startCol, y: absoluteLine + 1 },
            end: { x: link.endCol, y: absoluteLine + 1 },
          },
          text: link.text,
          action: { kind: 'file', targets: link.targets },
        }));
        const buffer = term.buffer?.active;
        const placedByText: ResolvedTerminalLink[] =
          buffer && typeof buffer.getLine === 'function' && typeof buffer.length === 'number'
            ? terminalTextLinksOnRow(props.textSpans ?? [], buffer as BufferLike, absoluteLine).map(
                link => ({
                  range: link.range,
                  text: link.text,
                  action: { kind: 'file', targets: link.targets },
                }),
              )
            : [];
        return [...placedByPosition, ...placedByText];
      };
      // The buffer xterm shows now — main or alternate screen (TLINK-AREQ7).
      const activeBuffer = (): BufferLike | undefined => {
        const active = term.buffer?.active;
        return active && typeof active.getLine === 'function' && typeof active.length === 'number'
          ? (active as BufferLike)
          : undefined;
      };
      const smartLinks = async (
        top: number,
        rows: number,
        spans: ResolvedTerminalLink[],
      ): Promise<ResolvedTerminalLink[]> => {
        const resolver = props.linkResolver;
        const buffer = activeBuffer();
        const occupied = spans.map(link => link.range);
        const found =
          resolver && buffer
            ? await (
                rows === 1
                  ? resolver.linksForRow(buffer, top, occupied)
                  : resolver.linksForRows(buffer, top, rows, occupied)
              ).catch(() => [])
            : [];
        return [...spans, ...found].sort((a, b) => compareRanges(a.range, b.range));
      };
      const toXtermLink = (link: ResolvedTerminalLink): XtermLink => ({
        range: link.range,
        text: link.text,
        decorations: { pointerCursor: true, underline: true },
        activate: event => followLink(link, event),
        hover: event => {
          showLinkTip(link, event);
          // Warm the session the link names, so following it is instant
          // (TLINK-AREQ3, TDP-AREQ1).
          if (link.action.kind === 'session') props.onWarmSession?.(link.action.sessionId);
        },
        leave: () => setLinkTip(null),
      });

      let linkDisposable: { dispose(): void } | undefined;
      if (typeof term.registerLinkProvider === 'function') {
        linkDisposable = term.registerLinkProvider({
          provideLinks: (bufferLineNumber, callback) => {
            // `bufferLineNumber` is a 1-based absolute buffer line index.
            const absoluteLine = bufferLineNumber - 1;
            const spans = spanLinksOn(absoluteLine);
            const answer = (links: ResolvedTerminalLink[]) =>
              callback(links.length > 0 ? links.map(toXtermLink) : undefined);
            if (!props.linkResolver) {
              answer(spans);
              return;
            }
            void smartLinks(absoluteLine, 1, spans).then(answer);
          },
        });
      }

      // The keyboard list of the links on screen (TLINK-AREQ5).
      focusTerminal = () => term.focus?.();
      // Shown after being warm: the same terminal starts taking focus, unless
      // the form beside it holds the focus (`autoFocus` off).
      runWithOwner(owner, () =>
        createEffect(
          on(
            () => props.inputEnabled !== false,
            enabled => {
              if (enabled && !readOnly() && props.autoFocus !== false) term.focus?.();
            },
            { defer: true },
          ),
        ),
      );
      setOpenLinkList(() => async () => {
        const top = term.buffer?.active.viewportY ?? term.buffer?.active.baseY ?? 0;
        const rows = term.rows ?? DEFAULT_ROWS;
        const spans: ResolvedTerminalLink[] = [];
        for (let row = top; row < top + rows; row += 1) spans.push(...spanLinksOn(row));
        const links = await smartLinks(top, rows, spans);
        if (disposed) return;
        setLinkMenu({
          title: format(t`Links on screen`),
          emptyText: format(t`No links on the screen`),
          items: links.map(link => ({
            label: link.text,
            description: describeTerminalLink(link),
            choose: () => followLink(link),
          })),
        });
      });

      const recordingUrl = props.recordingUrl;
      if (recordingUrl) {
        cleanup = playRecording(
          term,
          recordingUrl,
          anchorTracker,
          () => linkDisposable,
          grid => {
            props.onGrid?.(grid);
            gridChanged();
          },
          props.createEventSource,
          () => props.onRecordingWithoutTerminal?.(),
          gate,
        );
        if (disposed) cleanup();
        return;
      }

      // Forward keystrokes to the agent unless read-only — as asked, or as
      // the server granted. A paste arrives here as one string, already
      // wrapped in bracketed-paste markers when the agent enabled the mode.
      // This panel is one of the session's viewers: it reports the grid its
      // area holds at its fixed font and whether it is active; the server
      // sizes the PTY to the smallest active viewer's grid
      // (specs/WebUI-Terminal-Size.md).
      const reporter = createViewerReporter({
        measure: () => measurePane() ?? undefined,
        send: frame => {
          try {
            socket?.send(JSON.stringify(frame));
          } catch {
            /* socket not ready */
          }
        },
        // A warm page's terminal follows without being shown: not active.
        visible: () =>
          props.inputEnabled !== false &&
          (typeof document === 'undefined' || document.visibilityState !== 'hidden'),
        focused: () => typeof document !== 'undefined' && host.contains(document.activeElement),
      });
      const onActivity = () => reporter.activity();
      const onVisibility = () => reporter.visibilityChanged();
      host.addEventListener('focusin', onActivity);
      host.addEventListener('pointerdown', onActivity);
      host.addEventListener('keydown', onActivity);
      // Losing focus starts the idle window: the panel had focus until now.
      host.addEventListener('focusout', onActivity);
      if (typeof document !== 'undefined') {
        document.addEventListener('visibilitychange', onVisibility);
      }
      paneResized = () => reporter.resized();
      runWithOwner(owner, () =>
        createEffect(
          on(
            () => props.inputEnabled !== false,
            () => reporter.visibilityChanged(),
            { defer: true },
          ),
        ),
      );

      // Predictive local echo (WebUI-PRD LECHO-AREQ1..7). Only this live panel
      // predicts: a recording, a read-only view and an observer never reach
      // `localEcho.input` below.
      const localEcho = new LocalEchoPredictor({ enabled: localEchoOn() });
      const echoDecoder = new TextDecoder();
      setLocalEchoEnabled = on => {
        writeLocalEchoPreference(on);
        setLocalEchoOn(on);
        const rollback = localEcho.setEnabled(on);
        if (rollback) writeLive(rollback);
      };
      // Expiry needs a clock, not an event: a keystroke the server never echoes
      // is rolled back once it is old enough.
      const expiryTimer = setInterval(() => {
        const rollback = localEcho.expire(performance.now());
        if (rollback) writeLive(rollback);
      }, 250);

      if (props.readOnly !== true) {
        term.onData((data: string) => {
          reporter.activity();
          if (grantedReadOnly() !== null) return;
          if (props.inputEnabled === false) return;
          // Drawn before the server echoes it, dim. Only the keystroke below
          // reaches the agent; the drawn text never does.
          const shown = localEcho.input(data, performance.now(), echoCursor());
          if (shown) writeLive(shown);
          try {
            socket?.send(
              JSON.stringify({ type: 'input', encoding: 'base64', data: stringToBase64(data) }),
            );
          } catch {
            /* socket not ready */
          }
        });
      }

      // Connect the terminal WebSocket (skipped in envs without WebSocket unless
      // a socket factory is injected).
      //
      // Fleet-Connect M12: the connection is re-established when the transport
      // drops. A terminal that went dead on the first network blip would be
      // useless on a laptop, and the server replays backlog on every attach,
      // so a reconnect repaints the current screen rather than resuming
      // mid-stream with a gap the user cannot see.
      let socket: TerminalSocket | null = null;
      let reconnectAttempts = 0;
      let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
      let closedForGood = false;

      const openSocket = (): TerminalSocket | null => {
        const makeSocket = props.createSocket;
        if (makeSocket) return makeSocket(props.wsUrl);
        if (typeof WebSocket !== 'undefined') {
          return new WebSocket(props.wsUrl) as unknown as TerminalSocket;
        }
        return null;
      };

      const scheduleReconnect = () => {
        // Not after an intentional teardown: a panel being unmounted must not
        // resurrect its own socket.
        if (closedForGood) return;
        reconnectAttempts += 1;
        // Capped exponential backoff. Uncapped doubling leaves a terminal dark
        // long after the server came back.
        const delay = Math.min(1000 * 2 ** (reconnectAttempts - 1), 30_000);
        reconnectTimer = setTimeout(() => {
          socket = wire(openSocket());
        }, delay);
      };

      const wire = (next: TerminalSocket | null): TerminalSocket | null => {
        next?.addEventListener('open', () => {
          // A successful connection resets the backoff, so a link that flaps
          // repeatedly recovers quickly each time rather than compounding.
          reconnectAttempts = 0;
          setDisconnected(false);
          // Every connection is a new viewer: report from scratch.
          reporter.connected();
        });
        next?.addEventListener('close', () => {
          reporter.disconnected();
          if (!closedForGood) setDisconnected(true);
          scheduleReconnect();
        });
        next?.addEventListener('message', onMessage);
        return next;
      };

      const onMessage = (event: { data: string }) => {
        let frame: Record<string, unknown>;
        try {
          frame = JSON.parse(event.data) as Record<string, unknown>;
        } catch {
          return;
        }
        switch (frame['type']) {
          case 'hello': {
            const hello = parseHelloFrame(frame);
            setGrantedReadOnly(
              hello?.readOnly ? { ...(hello.reason ? { reason: hello.reason } : {}) } : null,
            );
            break;
          }
          case 'pty': {
            const data = frame['data'];
            if (typeof data === 'string' && frame['snapshot'] === true) {
              // A screen snapshot (on attach, a reconnect or a repaint) is
              // not PTY output: write it as is, then count PTY offsets from
              // where it stands.
              const offset = typeof frame['offset'] === 'number' ? frame['offset'] : undefined;
              // A repaint replaces the screen, so drop any drawn prediction first,
              // and learn whether the snapshot is on the alternate screen.
              const rollback = localEcho.reset();
              if (rollback) writeLive(rollback);
              const snapshot = base64ToBytes(data);
              localEcho.observeRepaint(new TextDecoder().decode(snapshot));
              anchorTracker.paintSnapshot(snapshot, offset, (segment, done) =>
                writeLive(segment, done),
              );
              gate.snapshotAt(offset);
            } else if (typeof data === 'string') {
              const bytes = base64ToBytes(data);
              // Predictions are reconciled with these bytes: a drawn prediction is
              // rolled back before the server's text, and any still unconfirmed
              // is drawn again after it (LECHO-AREQ4).
              const { prefix, suffix } = localEcho.output(
                echoDecoder.decode(bytes, { stream: true }),
                performance.now(),
                echoCursor(),
              );
              if (prefix) writeLive(prefix);
              // Feed through the anchor tracker (which writes to xterm split at
              // line boundaries) so `anchor_byte` → buffer-line stays accurate.
              anchorTracker.feed(bytes, (segment, done) => writeLive(segment, done));
              if (suffix) writeLive(suffix);
              gate.wrote(bytes.length);
            }
            break;
          }
          case 'resize': {
            const nextCols = Number(frame['cols']);
            const nextRows = Number(frame['rows']);
            if (
              Number.isFinite(nextCols) &&
              Number.isFinite(nextRows) &&
              nextCols > 0 &&
              nextRows > 0
            ) {
              // The grid is changing under any drawn prediction: roll it back first.
              const rollback = localEcho.reset();
              if (rollback) writeLive(rollback);
              term.resize(nextCols, nextRows);
              props.onGrid?.({ cols: nextCols, rows: nextRows });
              gridChanged();
            }
            break;
          }
          case 'exit': {
            // Roll back any drawn prediction while the cursor is still on the
            // prompt line, before the banner moves it, and stop predicting: the
            // agent is gone, and the page may not have switched to read-only yet.
            const rollback = localEcho.setEnabled(false);
            if (rollback) writeLive(rollback);
            // The cursor goes with the agent (VIEW-6).
            writeLive('\r\n\x1b[2m[process exited]\x1b[0m\r\n\x1b[?25l');
            setExited(true);
            gate.end();
            // The agent is gone: the next attach would be refused with 409
            // (the session has ended), so the drop that follows is final.
            closedForGood = true;
            break;
          }
          default:
            break;
        }
      };

      socket = wire(openSocket());

      cleanup = () => {
        closedForGood = true;
        fitObserver?.disconnect();
        cancelAnimationFrame(fitFrame);
        host.removeEventListener('scroll', updateMoreBeyond);
        reporter.dispose();
        host.removeEventListener('focusin', onActivity);
        host.removeEventListener('pointerdown', onActivity);
        host.removeEventListener('keydown', onActivity);
        host.removeEventListener('focusout', onActivity);
        if (typeof document !== 'undefined') {
          document.removeEventListener('visibilitychange', onVisibility);
        }
        if (reconnectTimer !== undefined) clearTimeout(reconnectTimer);
        clearInterval(expiryTimer);
        try {
          socket?.close();
        } catch {
          /* ignore */
        }
        try {
          linkDisposable?.dispose();
        } catch {
          /* ignore */
        }
        disposeTerminal(term);
      };
      if (disposed) cleanup();
    })();

    onCleanup(() => {
      disposed = true;
      stopTheme();
      cleanup();
    });
  });

  return (
    <div
      ref={frame}
      class={`relative flex h-full min-h-0 w-full flex-col gap-1.5 p-2 ${props.class ?? ''}`}
    >
      {/* One quiet strip above the terminal says why nothing typed is sent, or
          that the session ended or dropped (VIEW-8, VIEW-12); it pushes the
          grid down rather than covering it. The local-echo toggle shares the
          row where a viewer can type (LECHO-AREQ2; the choice is this
          browser's alone), and so does the size chip when the grid is
          larger than the pane (VIEW-3), never over the grid. */}
      <Show when={strip() || sizeNote() || (!readOnly() && props.recordingUrl === undefined)}>
        <div class="flex min-h-7 shrink-0 items-center gap-2">
          <Present when={strip()}>
            {current => (
              <div
                class={`
                  flex min-h-7 min-w-0 flex-1 items-center gap-2 rounded-md px-2.5 py-1 text-xs
                  ${STRIP_TONE[current().tone]}
                `}
                data-testid="terminal-readonly-reason"
                data-tone={current().tone}
                role="status"
              >
                <svg
                  class="h-3.5 w-3.5 flex-none"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="2"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  {STRIP_ICON[current().tone]}
                </svg>
                <span class="truncate" title={current().text}>
                  {current().text}
                </span>
              </div>
            )}
          </Present>
          <Present when={sizeNote()}>
            {note => (
              <span
                data-testid="terminal-size-note"
                title={note().long}
                class={`
                  ms-auto shrink-0 whitespace-nowrap px-2 py-0.5 text-xs tabular-nums text-muted
                `}
              >
                {note().short}
              </span>
            )}
          </Present>
          <Show when={!readOnly() && props.recordingUrl === undefined}>
            <button
              type="button"
              data-testid="terminal-local-echo-toggle"
              aria-pressed={localEchoOn()}
              title={format(
                t`Draw typed characters before the agent echoes them, on a slow link. Stored in this browser.`,
              )}
              onClick={() => setLocalEchoEnabled(!localEchoOn())}
              class={`btn btn-ghost btn-sm ${sizeNote() ? '' : 'ms-auto'}`}
            >
              {localEchoOn()
                ? format(t({ comment: 'A toggle: predictive local echo is on.' })`Local echo: on`)
                : format(
                    t({ comment: 'A toggle: predictive local echo is off.' })`Local echo: off`,
                  )}
            </button>
          </Show>
        </div>
      </Show>
      {/* The terminal: a framed panel in the theme's terminal colours (VIEW-4),
          its edge in the brand colour while keys go to the agent (VIEW-7). */}
      <div
        class={`
          relative flex min-h-0 w-full flex-1 flex-col overflow-hidden rounded-md
          border border-terminal-frame bg-terminal focus-within:border-brand-primary
        `}
        dir="ltr"
      >
        {/* Hidden (laid out, not shown) until it has caught up: the backlog
            is never replayed in view. It keeps 8 px clear of the frame on
            every side (VIEW-48); a grid larger than the pane scrolls both
            ways, its bars shown (VIEW-3). */}
        <div
          ref={container}
          class="min-h-0 w-full flex-1 overflow-auto bg-terminal p-2"
          style={{
            ...(revealed() ? {} : { visibility: 'hidden' }),
            ...(sizeNote()
              ? { 'scrollbar-color': 'var(--scrollbar-thumb-hover) transparent' }
              : {}),
          }}
          data-testid="terminal-panel"
          data-session-id={props.sessionId}
          data-viewer-size={viewerSizeAttr()}
          data-readonly={readOnly() ? 'true' : 'false'}
          data-caught-up={revealed() ? 'true' : 'false'}
        />
        {/* Meanwhile, the latest state, read-only and laid out alike. */}
        <Show when={!revealed() && latest()}>
          {moment => (
            <TerminalSeekPreview
              bare
              atMs={moment().atMs}
              load={async () => moment()}
              {...(props.recordingUrl ? { trailer: END_OF_RECORDING } : {})}
            />
          )}
        </Show>
        {/* The grid continues past this edge: it fades out rather than
            stopping mid-glyph at the frame. */}
        <Show when={moreBeyond().right}>
          <div
            aria-hidden="true"
            data-testid="terminal-more-right"
            class={`
              pointer-events-none absolute top-0 z-10 w-10 bg-gradient-to-l from-terminal
              to-transparent
            `}
            style={{ right: `${moreBeyond().barX}px`, bottom: `${moreBeyond().barY}px` }}
          />
        </Show>
        <Show when={moreBeyond().bottom}>
          <div
            aria-hidden="true"
            data-testid="terminal-more-below"
            class={`
              pointer-events-none absolute inset-x-0 z-10 h-6 bg-gradient-to-t from-terminal
              to-transparent
            `}
            style={{ right: `${moreBeyond().barX}px`, bottom: `${moreBeyond().barY}px` }}
          />
        </Show>
      </div>
      {/* Terminal links. Absolutely placed, so none of them changes the
          terminal's size; the tooltip never takes the pointer, so a click
          always reaches the link under it. The Links… control is reached with
          Tab and shown only while it has focus, so it never covers the grid. */}
      <Present when={linkTip()}>
        {tip => (
          <div
            role="tooltip"
            data-testid="terminal-link-tooltip"
            class={`
              popup-surface pointer-events-none absolute z-20 max-w-[32rem] truncate px-2 py-1
              text-xs text-heading
            `}
            style={{ left: `${tip().x}px`, top: `${tip().y}px` }}
          >
            {tip().text}
          </div>
        )}
      </Present>
      <Present when={openLinkList()}>
        {open => (
          <button
            type="button"
            data-testid="terminal-links-button"
            aria-keyshortcuts="Control+Shift+L"
            title={format(t`Links on screen (Ctrl+Shift+L)`)}
            onClick={() => void open()()}
            class={`
              sr-only absolute end-3 top-2 z-10 rounded border border-bdr bg-surface-card px-2 py-0.5
              text-xs text-secondary focus:not-sr-only focus:absolute
            `}
          >
            {format(t`Links…`)}
          </button>
        )}
      </Present>
      <Present when={linkMenu()}>
        {menu => (
          <TerminalLinksMenu
            title={menu().title}
            items={menu().items}
            anchor={menu().anchor}
            {...(menu().emptyText ? { emptyText: menu().emptyText } : {})}
            onClose={closeLinkMenu}
          />
        )}
      </Present>
    </div>
  );
}

export default TerminalPanel;
