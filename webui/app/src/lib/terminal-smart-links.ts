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
 *    the session names the hub knows (`webui-shared/lib/session-link-directory`);
 * 3. resolve each one (TLINK-AREQ2) and return only those that resolved, with
 *    the cell range and the action a click takes.
 *
 * Nothing here touches the byte stream (TLINK-AREQ8) or the DOM: the panel
 * registers the provider and performs the actions, and the route supplies the
 * network calls, so every rule below is testable with injected functions.
 */

import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import type { SessionLinkDirectory } from '@agent-harbor/webui-shared/lib/session-link-directory';
import {
  readLogicalLine,
  type BufferLike,
  type CellRange,
} from '@agent-harbor/webui-shared/lib/terminal-buffer-text';
import {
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
  /** `GET /sessions/{id}`: the session when the hub knows it, else null. */
  lookupSession(id: string): Promise<{ id: string; label?: string } | null>;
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

/**
 * Resolves terminal tokens into links, caching what the server answered for
 * the life of the page (TLINK-AREQ2): an answer that names nothing is cached
 * like one that names something, a failed request is not, and one request in
 * flight is shared by every row that shows its token.
 */
export class TerminalLinkResolver {
  /** Path answers, keyed by snapshot and token (with its location). */
  private readonly paths = new Map<string, Promise<TerminalLinkAction | null>>();
  /** Hub answers for full ids outside the directory. */
  private readonly hubSessions = new Map<string, Promise<TerminalLinkAction | null>>();

  constructor(private readonly deps: TerminalLinkResolverDeps) {}

  /**
   * The resolved links that touch buffer row `y` (0-based) of `buffer` — the
   * buffer that is active when xterm.js asks, main or alternate screen
   * (TLINK-AREQ7). Candidates overlapping an `occupied` range (an executor
   * link span already shown there) are skipped without a request.
   */
  async linksForRow(
    buffer: BufferLike,
    y: number,
    occupied: readonly CellRange[] = [],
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
    const place = (start: number, end: number, resolve: Candidate['resolve']) => {
      const range = line.rangeFor(start, end);
      if (!range || range.start.y > row || range.end.y < row) return;
      if (occupied.some(other => rangesOverlap(range, other))) return;
      if (candidates.some(other => rangesOverlap(range, other.range))) return;
      candidates.push({ range, text: line.text.slice(start, end), resolve });
    };

    // Names first: they are known sessions, while a token is only a shape.
    const viewed = this.deps.viewedSessionId();
    const names =
      this.deps.directory()?.findNames(line.text, viewed ? { excludeId: viewed } : {}) ?? [];
    for (const name of names) {
      const action: TerminalLinkAction = { kind: 'session', sessionId: name.id, label: name.label };
      place(name.start, name.end, async () => action);
    }
    for (const token of findTerminalTokens(line.text)) {
      place(token.start, token.end, () => this.resolveToken(token));
    }

    const resolved = await Promise.all(
      candidates.map(async candidate => {
        const action = await candidate.resolve().catch(() => null);
        return action ? { range: candidate.range, text: candidate.text, action } : null;
      }),
    );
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
    const perRow = await Promise.all(
      Array.from({ length: Math.max(0, rows) }, (_, index) =>
        this.linksForRow(buffer, top + index, occupied),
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

  /** Resolve one recognized token; null when it is not a link. */
  resolveToken(token: TerminalToken): Promise<TerminalLinkAction | null> {
    switch (token.kind) {
      case 'url':
        return Promise.resolve({ kind: 'url', url: token.value });
      case 'session-id':
        return this.resolveSessionId(token.value);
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

  private askHub(id: string): Promise<TerminalLinkAction | null> {
    const cached = this.hubSessions.get(id);
    if (cached) return cached;
    const pending = this.deps.lookupSession(id).then(
      (session): TerminalLinkAction | null => {
        if (!session) return null;
        const label = session.label?.trim();
        return { kind: 'session', sessionId: session.id, ...(label ? { label } : {}) };
      },
      error => {
        // A failure is not an answer: forget it, so the next hover asks again.
        this.hubSessions.delete(id);
        throw error;
      },
    );
    this.hubSessions.set(id, pending);
    return pending;
  }

  private resolvePathToken(token: TerminalToken): Promise<TerminalLinkAction | null> {
    const sessionId = this.deps.viewedSessionId();
    if (!sessionId) return Promise.resolve(null);
    const snapshotId = this.deps.snapshotId();
    const key = [sessionId, snapshotId ?? '', token.value, token.line ?? '', token.col ?? ''].join(
      '\u0000',
    );
    const cached = this.paths.get(key);
    if (cached) return cached;
    const pending = this.resolvePathUncached(sessionId, snapshotId, token).then(
      ({ action, answered }) => {
        if (!answered) this.paths.delete(key);
        return action;
      },
      error => {
        this.paths.delete(key);
        throw error;
      },
    );
    this.paths.set(key, pending);
    return pending;
  }

  /**
   * The resolution order of TLINK-AREQ2: `resolve-path` when the server can
   * run it for this session, else (or when it fails) the metadata check of a
   * workspace-relative token. `answered` is false when the outcome rests on a
   * failed request and must not be cached.
   */
  private async resolvePathUncached(
    sessionId: string,
    snapshotId: string | undefined,
    token: TerminalToken,
  ): Promise<{ action: TerminalLinkAction | null; answered: boolean }> {
    let answered = true;
    if (this.deps.canResolvePaths()) {
      try {
        const candidates = await this.deps.resolvePath(sessionId, {
          token: token.value,
          ...(token.line !== undefined ? { line: token.line } : {}),
          ...(token.col !== undefined ? { col: token.col } : {}),
          ...(snapshotId ? { atSnapshot: snapshotId } : {}),
        });
        const targets = candidates.filter(openable).map(target => withLocation(target, token));
        return { action: targets.length > 0 ? { kind: 'file', targets } : null, answered };
      } catch {
        answered = false;
      }
    }
    const relative = workspaceRelative(token.value);
    if (!relative) return { action: null, answered };
    const exists = await this.metadataCheck(sessionId, relative, snapshotId);
    if (!exists) return { action: null, answered };
    return {
      action: { kind: 'file', targets: [withLocation({ path: relative, exists: true }, token)] },
      answered,
    };
  }

  /** Metadata checks, shared by spellings of the same path (`x` and `./x`). */
  private readonly existence = new Map<string, Promise<boolean>>();

  private metadataCheck(
    sessionId: string,
    path: string,
    snapshotId: string | undefined,
  ): Promise<boolean> {
    const key = [sessionId, snapshotId ?? '', path].join('\u0000');
    const cached = this.existence.get(key);
    if (cached) return cached;
    const pending = this.deps.fileExists(sessionId, path, snapshotId).catch(error => {
      this.existence.delete(key);
      throw error;
    });
    this.existence.set(key, pending);
    return pending;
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
export function describeTerminalLink(link: ResolvedTerminalLink): string {
  const action = link.action;
  switch (action.kind) {
    case 'file':
      return action.targets.length === 1
        ? `Open ${locationOf(action.targets[0]!)} in the sidebar`
        : `${action.targets.length} files match ${link.text}: click to choose`;
    case 'session':
      return action.label
        ? `Switch to session ${action.label} (${shortId(action.sessionId)})`
        : `Switch to session ${shortId(action.sessionId)}`;
    case 'url':
      return `Open ${action.url} in a new tab`;
  }
}
