/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Smart links in the task details terminal (specs/WebUI-Terminal-Links.md).
 *
 * xterm.js asks a link provider for the links of one buffer row when the
 * pointer moves onto it, and takes the answer asynchronously
 * (https://xtermjs.org/docs/api/terminal/interfaces/ilinkprovider/). The
 * {@link TerminalLinkResolver} answers that question:
 *
 * 1. read the row's logical line (wrapped rows joined, columns in cells:
 *    `webui-shared/lib/terminal-buffer-text`);
 * 2. recognize candidate tokens (`webui-shared/lib/terminal-link-tokens`) and
 *    the session names and handles the hub knows
 *    (`webui-shared/lib/session-link-directory`);
 * 3. resolve each one (TLINK-AREQ2) and return only those that resolved, with
 *    the cell range and the action a click takes.
 *
 * Nothing here touches the byte stream (TLINK-AREQ8) or the DOM: the panel
 * registers the provider and performs the actions, and the route supplies the
 * network calls, so every rule below is testable with injected functions.
 */

import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import {
  sameSessionHandle,
  type SessionLinkDirectory,
} from '@agent-harbor/webui-shared/lib/session-link-directory';
import {
  readLogicalLine,
  type BufferLike,
  type CellRange,
} from '@agent-harbor/webui-shared/lib/terminal-buffer-text';
import {
  findSessionHandles,
  findTerminalTokens,
  type TerminalToken,
} from '@agent-harbor/webui-shared/lib/terminal-link-tokens';

/** What following a terminal link does (TLINK-AREQ3). */
export type TerminalLinkAction =
  /** Open in the files sidebar; several targets open a menu to choose from. */
  | { kind: 'file'; targets: LinkTarget[] }
  /** Switch the page to this session. */
  | { kind: 'session'; sessionId: string; label?: string }
  /** Open in a new tab. */
  | { kind: 'url'; url: string };

/** A resolved link positioned on the terminal grid. */
export interface ResolvedTerminalLink {
  /** 1-based inclusive cell range (xterm.js `IBufferRange`). */
  range: CellRange;
  /** The text the link covers. */
  text: string;
  action: TerminalLinkAction;
}

/**
 * A resolved link inside a plain string (not a terminal row): its UTF-16
 * offsets in the string, the text it covers, and what following it does.
 */
export interface ResolvedTextLink {
  /** Offset of the first character (inclusive). */
  start: number;
  /** Offset after the last character (exclusive). */
  end: number;
  text: string;
  action: TerminalLinkAction;
}

/** The request the resolver makes of `POST /sessions/{id}/resolve-path`. */
export interface PathResolutionRequest {
  token: string;
  line?: number;
  col?: number;
  atSnapshot?: string;
}

/** What the resolver needs from the page. */
export interface TerminalLinkResolverDeps {
  /** The session the page shows: its workspace resolves paths, and it never links to itself. */
  viewedSessionId(): string | undefined;
  /**
   * Whether the server can run `resolve-path` for the viewed session: false
   * when the session's machine withholds its workspace (a direct session).
   */
  canResolvePaths(): boolean;
  /** The time-travel snapshot the page views, if any. */
  snapshotId(): string | undefined;
  /** The current directory, if one has loaded. */
  directory(): SessionLinkDirectory | undefined;
  /**
   * Called when a session token missed (or nothing has loaded): may re-read
   * the session list, throttled by the store, and resolves to the directory
   * to use.
   */
  refreshDirectory(): Promise<SessionLinkDirectory | undefined>;
  /**
   * `GET /sessions/{id}`, where the id may be a handle (`<host>:<name>`,
   * TLINK-AREQ9): the session when the hub knows it, else null.
   */
  lookupSession(id: string): Promise<{ id: string; label?: string; handle?: string } | null>;
  /** `POST /sessions/{id}/resolve-path`: ranked candidates, empty for none. Rejects on failure. */
  resolvePath(sessionId: string, request: PathResolutionRequest): Promise<LinkTarget[]>;
  /** File metadata of a workspace-relative path: whether that file exists. Rejects on failure. */
  fileExists(sessionId: string, path: string, snapshotId: string | undefined): Promise<boolean>;
}

/** Whether two 1-based inclusive cell ranges share a cell (row-major order). */
function rangesOverlap(a: CellRange, b: CellRange): boolean {
  const before = (p: { x: number; y: number }, q: { x: number; y: number }) =>
    p.y < q.y || (p.y === q.y && p.x < q.x);
  return !before(a.end, b.start) && !before(b.end, a.start);
}

/**
 * A workspace-relative spelling of `path` for the metadata check, or
 * undefined when it has none: an absolute or home path cannot be placed in a
 * workspace whose root is withheld, and `..` climbs out of it.
 */
function workspaceRelative(path: string): string | undefined {
  if (path.startsWith('/') || path.startsWith('~')) return undefined;
  const segments = path.split('/').filter(segment => segment !== '' && segment !== '.');
  if (segments.length === 0 || segments.includes('..')) return undefined;
  return segments.join('/');
}

/** Only an existing file can open in the sidebar. */
function openable(target: LinkTarget): boolean {
  return target.exists !== false && target.isDir !== true;
}

function withLocation(target: LinkTarget, token: TerminalToken): LinkTarget {
  const located: LinkTarget = { ...target };
  if (token.line !== undefined && located.line == null) located.line = token.line;
  if (token.col !== undefined && located.col == null) located.col = token.col;
  return located;
}

/** How long one request may take before it counts as failed (TLINK-AREQ2). */
export const REQUEST_TIMEOUT_MS = 3_000;
/**
 * A failed request is not asked again for this long. xterm.js asks the
 * provider again on every redraw of the hovered row, and an agent's spinner
 * redraws several times a second, so retrying at once would be a stream.
 */
export const FAILURE_RETRY_MS = 10_000;
/**
 * An answer that names nothing is trusted this long, so a path printed before
 * its file was created ("Creating src/new.ts") links once it exists.
 */
export const NEGATIVE_ANSWER_TTL_MS = 60_000;
/** At most this many requests run at once. */
export const MAX_CONCURRENT_REQUESTS = 4;
/** At most this many path candidates of one row are resolved. */
export const MAX_PATHS_PER_ROW = 8;
/** At most this many path candidates are resolved for one link list. */
export const MAX_PATHS_PER_LIST = 32;
/** At most this many handles of one row are asked of the hub (TLINK-AREQ9). */
export const MAX_HANDLE_LOOKUPS_PER_ROW = 4;
/** At most this many handles are asked of the hub for one link list. */
export const MAX_HANDLE_LOOKUPS_PER_LIST = 16;
/**
 * A hub answer for a handle is trusted this long, found or not: tmux window
 * names are reused, so a handle may name a new session after a relaunch.
 */
export const HANDLE_ANSWER_TTL_MS = 60_000;

/** What a request produced, and how long it may be trusted (forever when undefined). */
interface Answer<T> {
  value: T;
  ttlMs?: number;
}

/**
 * Answers by key: one request in flight is shared by every caller, an answer
 * is kept for its time to live, and a failure is kept (as a rejection) for
 * {@link FAILURE_RETRY_MS}, after which the next caller asks again.
 */
class AnswerCache<T> {
  private readonly entries = new Map<string, { pending: Promise<T>; expiresAt?: number }>();

  constructor(private readonly now: () => number) {}

  get(key: string, ask: () => Promise<Answer<T>>): Promise<T> {
    const entry = this.entries.get(key);
    if (entry && (entry.expiresAt === undefined || entry.expiresAt > this.now())) {
      return entry.pending;
    }
    const fresh: { pending: Promise<T>; expiresAt?: number } = {
      pending: Promise.resolve() as Promise<T>,
    };
    fresh.pending = ask().then(
      answer => {
        if (answer.ttlMs !== undefined) fresh.expiresAt = this.now() + answer.ttlMs;
        return answer.value;
      },
      error => {
        fresh.expiresAt = this.now() + FAILURE_RETRY_MS;
        throw error;
      },
    );
    // A rejection a caller never awaits is still handled.
    fresh.pending.catch(() => undefined);
    this.entries.set(key, fresh);
    return fresh.pending;
  }
}

/** Runs at most `max` tasks at a time; the rest wait their turn. */
class RequestLimiter {
  private active = 0;
  private readonly waiting: Array<() => void> = [];

  constructor(private readonly max: number) {}

  async run<T>(task: () => Promise<T>): Promise<T> {
    if (this.active >= this.max) await new Promise<void>(resolve => this.waiting.push(resolve));
    this.active += 1;
    try {
      return await task();
    } finally {
      this.active -= 1;
      this.waiting.shift()?.();
    }
  }
}

/** `promise`, or a rejection once `ms` have passed. */
function withTimeout<T>(promise: Promise<T>, ms: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`no answer within ${ms} ms`)), ms);
    promise.then(
      value => {
        clearTimeout(timer);
        resolve(value);
      },
      error => {
        clearTimeout(timer);
        reject(error);
      },
    );
  });
}

export interface TerminalLinkResolverOptions {
  /** Milliseconds now; injectable for tests. */
  now?: () => number;
}

/**
 * Resolves terminal tokens into links (TLINK-AREQ2), for the life of one page.
 *
 * - An answer is cached: one that names something for the page, one that
 *   names nothing for {@link NEGATIVE_ANSWER_TTL_MS}.
 * - A failed or timed-out request ({@link REQUEST_TIMEOUT_MS}) is not asked
 *   again for {@link FAILURE_RETRY_MS}.
 * - One request in flight is shared by every row that shows its token, at
 *   most {@link MAX_CONCURRENT_REQUESTS} run at once, and a row resolves at
 *   most {@link MAX_PATHS_PER_ROW} path candidates.
 */
export class TerminalLinkResolver {
  private readonly now: () => number;
  /** Path answers, keyed by session, snapshot and token (with its location). */
  private readonly paths: AnswerCache<TerminalLinkAction | null>;
  /** Hub answers for full ids and handles outside the directory. */
  private readonly hubSessions: AnswerCache<TerminalLinkAction | null>;
  /** Metadata checks, shared by spellings of one path (`x` and `./x`). */
  private readonly existence: AnswerCache<boolean>;
  private readonly limiter = new RequestLimiter(MAX_CONCURRENT_REQUESTS);

  constructor(
    private readonly deps: TerminalLinkResolverDeps,
    options: TerminalLinkResolverOptions = {},
  ) {
    this.now = options.now ?? (() => Date.now());
    this.paths = new AnswerCache(this.now);
    this.hubSessions = new AnswerCache(this.now);
    this.existence = new AnswerCache(this.now);
  }

  /** One request, through the limiter and under the timeout. */
  private request<T>(ask: () => Promise<T>): Promise<T> {
    return this.limiter.run(() => withTimeout(ask(), REQUEST_TIMEOUT_MS));
  }

  /**
   * The resolved links that touch buffer row `y` (0-based) of `buffer` — the
   * buffer that is active when xterm.js asks, main or alternate screen
   * (TLINK-AREQ7). Candidates overlapping an `occupied` range (an executor
   * link span already shown there) are skipped without a request. `budget`
   * caps the path candidates several rows resolve together (the link list).
   */
  async linksForRow(
    buffer: BufferLike,
    y: number,
    occupied: readonly CellRange[] = [],
    budget?: { paths: number; handles: number },
  ): Promise<ResolvedTerminalLink[]> {
    const line = readLogicalLine(buffer, y);
    if (line.text.trim().length === 0) return [];
    const row = y + 1;

    type Candidate = {
      range: CellRange;
      text: string;
      resolve: () => Promise<TerminalLinkAction | null>;
    };
    const candidates: Candidate[] = [];
    const place = (start: number, end: number, resolve: Candidate['resolve']): boolean => {
      const range = line.rangeFor(start, end);
      if (!range || range.start.y > row || range.end.y < row) return false;
      if (occupied.some(other => rangesOverlap(range, other))) return false;
      if (candidates.some(other => rangesOverlap(range, other.range))) return false;
      candidates.push({ range, text: line.text.slice(start, end), resolve });
      return true;
    };

    // URLs and paths first: a session name inside one is part of it.
    const tokens = findTerminalTokens(line.text);
    for (const token of tokens) {
      if (token.kind === 'url') place(token.start, token.end, () => this.resolveToken(token));
    }
    const viewed = this.deps.viewedSessionId();
    const handles = findSessionHandles(line.text);
    // Handles and names are matched against the list, so a row holding one
    // loads it (the store throttles the read).
    const directory =
      this.deps.directory() ??
      (handles.length > 0 ? await this.deps.refreshDirectory() : undefined);
    // A handle the list holds claims its whole extent (TLINK-AREQ9), ahead
    // of a file name or id its host may read as and of the bare
    // `name@manager` inside it. One the hub must be asked about waits until
    // last, so a text that only looks like a handle takes nothing away.
    const askHub: TerminalToken[] = [];
    for (const handle of handles) {
      // Resolved with the viewed session included: its own handle claims the
      // extent too, so nothing inside it links to another session.
      const resolution = directory?.resolveHandle(handle.value) ?? ({ kind: 'none' } as const);
      if (resolution.kind === 'match' && resolution.id !== viewed) {
        place(handle.start, handle.end, () => this.resolveToken(handle));
      } else if (resolution.kind === 'match' || resolution.kind === 'ambiguous') {
        // Not a link, and no shorter name inside it is one either.
        place(handle.start, handle.end, async () => null);
      } else if (resolution.kind === 'ask-hub') {
        askHub.push(handle);
      }
    }
    let paths = 0;
    for (const token of tokens) {
      if (token.kind !== 'path') continue;
      if (paths >= MAX_PATHS_PER_ROW || (budget && budget.paths <= 0)) break;
      if (place(token.start, token.end, () => this.resolveToken(token))) {
        paths += 1;
        if (budget) budget.paths -= 1;
      }
    }
    const names = directory?.findNames(line.text, viewed ? { excludeId: viewed } : {}) ?? [];
    for (const name of names) {
      // A bare `name@manager` inside a handle is that handle's to name: on
      // another host it may be another session, and a host the list does not
      // name holds none the hub knows (Session-Handles.md SH-AREQ7). The full
      // `<host>:<label>` spelling starts with the handle and still links.
      if (handles.some(handle => name.start > handle.start && name.end <= handle.end)) continue;
      const action: TerminalLinkAction = { kind: 'session', sessionId: name.id, label: name.label };
      place(name.start, name.end, async () => action);
    }
    for (const token of tokens) {
      if (token.kind === 'session-id')
        place(token.start, token.end, () => this.resolveToken(token));
    }
    // Each one is a request, and any `<listed host>:<word>` (a shell prompt's
    // `host:dir`) has the shape, so they are capped like paths.
    let lookups = 0;
    for (const handle of askHub) {
      if (lookups >= MAX_HANDLE_LOOKUPS_PER_ROW || (budget && budget.handles <= 0)) break;
      if (place(handle.start, handle.end, () => this.resolveToken(handle))) {
        lookups += 1;
        if (budget) budget.handles -= 1;
      }
    }

    const resolved = await Promise.all(
      candidates.map(async candidate => {
        const action = await candidate.resolve().catch(() => null);
        return action ? { range: candidate.range, text: candidate.text, action } : null;
      }),
    );
    // The screen may have been redrawn while the answers were on their way:
    // links for text that is no longer there would open the wrong thing.
    if (readLogicalLine(buffer, y).text !== line.text) return [];
    // Reading order, whatever order the candidates were found in.
    return resolved
      .filter((link): link is ResolvedTerminalLink => link !== null)
      .sort((a, b) => a.range.start.y - b.range.start.y || a.range.start.x - b.range.start.x);
  }

  /** The links on rows `top` to `top + rows - 1`, each once (the keyboard list, TLINK-AREQ5). */
  async linksForRows(
    buffer: BufferLike,
    top: number,
    rows: number,
    occupied: readonly CellRange[] = [],
  ): Promise<ResolvedTerminalLink[]> {
    const budget = { paths: MAX_PATHS_PER_LIST, handles: MAX_HANDLE_LOOKUPS_PER_LIST };
    const perRow = await Promise.all(
      Array.from({ length: Math.max(0, rows) }, (_, index) =>
        this.linksForRow(buffer, top + index, occupied, budget),
      ),
    );
    const seen = new Set<string>();
    const links: ResolvedTerminalLink[] = [];
    for (const link of perRow.flat()) {
      const key = `${link.range.start.y}:${link.range.start.x}:${link.range.end.y}:${link.range.end.x}`;
      if (seen.has(key)) continue;
      seen.add(key);
      links.push(link);
    }
    return links;
  }

  /**
   * The URLs and workspace paths in a plain string, resolved as a terminal
   * row's are (the same token recognizer, the same TLINK-AREQ2 order, the
   * same caches and limits), for text that is no terminal: a feedback
   * option's description (specs/Agent-Feedback.md § "Related options").
   *
   * Paths resolve in `sessionId`'s workspace (the session that wrote the
   * text), the viewed session when omitted. At most
   * {@link MAX_PATHS_PER_ROW} paths are resolved; a token that does not
   * resolve, or whose request fails, is left out, so its text stays plain.
   * Session names and handles are not linked here: a description cites
   * files and pages, and a name-shaped word in prose is not a session.
   */
  async linksInText(text: string, sessionId?: string): Promise<ResolvedTextLink[]> {
    if (text.trim().length === 0) return [];
    const tokens = findTerminalTokens(text);
    const chosen: TerminalToken[] = [];
    const overlaps = (token: TerminalToken) =>
      chosen.some(other => token.start < other.end && other.start < token.end);
    // URLs first: a path inside a URL is part of it.
    for (const token of tokens) if (token.kind === 'url' && !overlaps(token)) chosen.push(token);
    let paths = 0;
    for (const token of tokens) {
      if (token.kind !== 'path' || overlaps(token)) continue;
      if (paths >= MAX_PATHS_PER_ROW) break;
      chosen.push(token);
      paths += 1;
    }
    const resolved = await Promise.all(
      chosen.map(async token => {
        const action = await (
          token.kind === 'path' ? this.resolvePathToken(token, sessionId) : this.resolveToken(token)
        ).catch(() => null);
        return action
          ? { start: token.start, end: token.end, text: text.slice(token.start, token.end), action }
          : null;
      }),
    );
    return resolved
      .filter((link): link is ResolvedTextLink => link !== null)
      .sort((a, b) => a.start - b.start);
  }

  /** Resolve one recognized token; null when it is not a link. */
  resolveToken(token: TerminalToken): Promise<TerminalLinkAction | null> {
    switch (token.kind) {
      case 'url':
        return Promise.resolve({ kind: 'url', url: token.value });
      case 'session-id':
        return this.resolveSessionId(token.value);
      case 'session-handle':
        return this.resolveSessionHandle(token.value);
      case 'path':
        return this.resolvePathToken(token);
    }
  }

  private async resolveSessionId(token: string): Promise<TerminalLinkAction | null> {
    const viewed = this.deps.viewedSessionId();
    let directory = this.deps.directory() ?? (await this.deps.refreshDirectory());
    if (!directory) return null;
    let resolution = directory.resolveId(token);
    if (resolution.kind === 'none') {
      // A session started after the last read: re-read (the store throttles).
      const refreshed = await this.deps.refreshDirectory();
      if (refreshed && refreshed !== directory) {
        directory = refreshed;
        resolution = directory.resolveId(token);
      }
    }
    switch (resolution.kind) {
      case 'match': {
        if (resolution.id === viewed) return null;
        const label = directory.entry(resolution.id)?.label?.trim();
        return { kind: 'session', sessionId: resolution.id, ...(label ? { label } : {}) };
      }
      case 'ask-hub':
        if (resolution.id === viewed) return null;
        return this.askHub(resolution.id);
      default:
        return null;
    }
  }

  /** TLINK-AREQ9: the listed handle, the host:description fallback, then the hub. */
  private async resolveSessionHandle(handle: string): Promise<TerminalLinkAction | null> {
    const viewed = this.deps.viewedSessionId();
    let directory = this.deps.directory() ?? (await this.deps.refreshDirectory());
    if (!directory) return null;
    let resolution = directory.resolveHandle(handle, viewed ? { excludeId: viewed } : {});
    if (resolution.kind === 'ask-hub') {
      // A session started after the last read: re-read (the store throttles).
      const refreshed = await this.deps.refreshDirectory();
      if (refreshed && refreshed !== directory) {
        directory = refreshed;
        resolution = directory.resolveHandle(handle, viewed ? { excludeId: viewed } : {});
      }
    }
    switch (resolution.kind) {
      case 'match': {
        const entry = directory.entry(resolution.id);
        // The handle names the session better than a free-text description.
        const label = entry?.handle?.trim() || entry?.label?.trim();
        return { kind: 'session', sessionId: resolution.id, ...(label ? { label } : {}) };
      }
      case 'ask-hub': {
        // Hosts compare case-insensitively, so `HOST:x` and `host:x` share an answer.
        const colon = resolution.handle.indexOf(':');
        const key = `handle\u0000${resolution.handle.slice(0, colon).toLowerCase()}${resolution.handle.slice(colon)}`;
        const action = await this.hubSessions.get(key, async () => {
          const session = await this.request(() => this.deps.lookupSession(resolution.handle));
          // The hub must answer with the session holding this very handle.
          if (
            !session ||
            !session.handle ||
            !sameSessionHandle(session.handle, resolution.handle)
          ) {
            return { value: null, ttlMs: HANDLE_ANSWER_TTL_MS };
          }
          return {
            value: { kind: 'session', sessionId: session.id, label: session.handle.trim() },
            ttlMs: HANDLE_ANSWER_TTL_MS,
          };
        });
        // Checked per call: the page may have moved to that very session.
        return action?.kind === 'session' && action.sessionId === viewed ? null : action;
      }
      default:
        return null;
    }
  }

  private askHub(id: string): Promise<TerminalLinkAction | null> {
    return this.hubSessions.get(id, async () => {
      const session = await this.request(() => this.deps.lookupSession(id));
      if (!session) return { value: null, ttlMs: NEGATIVE_ANSWER_TTL_MS };
      const label = session.label?.trim();
      return { value: { kind: 'session', sessionId: session.id, ...(label ? { label } : {}) } };
    });
  }

  private resolvePathToken(
    token: TerminalToken,
    inSession?: string,
  ): Promise<TerminalLinkAction | null> {
    const sessionId = inSession ?? this.deps.viewedSessionId();
    if (!sessionId) return Promise.resolve(null);
    const snapshotId = this.deps.snapshotId();
    const key = [sessionId, snapshotId ?? '', token.value, token.line ?? '', token.col ?? ''].join(
      '\u0000',
    );
    return this.paths.get(key, async () => {
      const action = await this.resolvePathUncached(sessionId, snapshotId, token);
      return action ? { value: action } : { value: null, ttlMs: NEGATIVE_ANSWER_TTL_MS };
    });
  }

  /**
   * The resolution order of TLINK-AREQ2: `resolve-path` when the server can
   * run it for this session, else (or when it fails) the metadata check of a
   * workspace-relative token. Rejects when no request could answer.
   */
  private async resolvePathUncached(
    sessionId: string,
    snapshotId: string | undefined,
    token: TerminalToken,
  ): Promise<TerminalLinkAction | null> {
    let failure: unknown;
    // Whether the server can run `resolve-path` is known for the viewed
    // session only; another session's is tried, and a failure falls back to
    // the metadata check below as it does for the viewed one.
    if (sessionId !== this.deps.viewedSessionId() || this.deps.canResolvePaths()) {
      try {
        const candidates = await this.request(() =>
          this.deps.resolvePath(sessionId, {
            token: token.value,
            ...(token.line !== undefined ? { line: token.line } : {}),
            ...(token.col !== undefined ? { col: token.col } : {}),
            ...(snapshotId ? { atSnapshot: snapshotId } : {}),
          }),
        );
        const targets = candidates.filter(openable).map(target => withLocation(target, token));
        return targets.length > 0 ? { kind: 'file', targets } : null;
      } catch (error) {
        failure = error;
      }
    }
    const relative = workspaceRelative(token.value);
    if (!relative) {
      if (failure !== undefined) throw failure;
      return null;
    }
    const key = [sessionId, snapshotId ?? '', relative].join('\u0000');
    const exists = await this.existence.get(key, async () => {
      const found = await this.request(() => this.deps.fileExists(sessionId, relative, snapshotId));
      return found ? { value: true } : { value: false, ttlMs: NEGATIVE_ANSWER_TTL_MS };
    });
    if (!exists) return null;
    return { kind: 'file', targets: [withLocation({ path: relative, exists: true }, token)] };
  }
}

/** The first eight characters of an id, as the task feed and `ah session list` show it. */
function shortId(id: string): string {
  return id.slice(0, 8);
}

function locationOf(target: LinkTarget): string {
  if (target.line == null) return target.path;
  return target.col == null
    ? `${target.path}:${target.line}`
    : `${target.path}:${target.line}:${target.col}`;
}

/** What following `link` does, in words: its tooltip and its line in the link list (TLINK-AREQ4). */
export function describeTerminalLink(link: ResolvedTerminalLink | ResolvedTextLink): string {
  const action = link.action;
  switch (action.kind) {
    case 'file': {
      if (action.targets.length === 1) {
        const location = locationOf(action.targets[0]!);
        return format(
          t({
            comment: 'location: a file path, optionally with :line:column',
          })`Open ${location} in the sidebar`,
        );
      }
      const count = action.targets.length;
      const text = link.text;
      return format(
        tn(
          '{$count} file matches {$text}: click to choose',
          '{$count} files match {$text}: click to choose',
          {
            count,
            text,
          },
        ),
      );
    }
    case 'session': {
      const id = shortId(action.sessionId);
      if (action.label) {
        const label = action.label;
        return format(
          t({
            comment: 'label: the session name; id: the first eight characters of its id',
          })`Switch to session ${label} (${id})`,
        );
      }
      return format(
        t({ comment: 'id: the first eight characters of the session id' })`Switch to session ${id}`,
      );
    }
    case 'url': {
      const url = action.url;
      return format(t({ comment: 'url: the link address, verbatim' })`Open ${url} in a new tab`);
    }
  }
}
