/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * "Open IDE": open a session's workspace in the user's editor (AUL-AREQ3,
 * specs/Handling-AH-URL-Scheme.md § "Opening the session's workspace in an
 * editor").
 *
 * The link names only the session and, optionally, the editor. The machine
 * and the folder come from the session as the app's own daemon reports it,
 * never from the link: a link can come from any web page. The editor is
 * opened through its URL scheme, because an app started from the Dock does
 * not find the editors' command-line tools on PATH.
 *
 * Everything that touches the daemon, the OS or the user is injected
 * ({@link EditorLaunchDeps}), so the decisions are tested without them.
 */

/** The editors `open_ide_preference` names. */
export type EditorId = 'vscode' | 'cursor' | 'windsurf';

/** What a link asks for: an editor, or the user's (`ask`). */
export type EditorRequest = EditorId | 'ask';

export interface EditorInfo {
  id: EditorId;
  label: string;
  /** The URL scheme the editor registers. */
  scheme: string;
}

export const EDITORS: readonly EditorInfo[] = Object.freeze([
  { id: 'vscode', label: 'VS Code', scheme: 'vscode' },
  { id: 'cursor', label: 'Cursor', scheme: 'cursor' },
  { id: 'windsurf', label: 'Windsurf', scheme: 'windsurf' },
]);

const EDITOR_BY_ID = new Map<string, EditorInfo>(EDITORS.map(editor => [editor.id, editor]));

export function isEditorId(value: unknown): value is EditorId {
  return typeof value === 'string' && EDITOR_BY_ID.has(value);
}

export function isEditorRequest(value: unknown): value is EditorRequest {
  return value === 'ask' || isEditorId(value);
}

/** The task label naming the connected server a session came from. */
const SERVER_LABEL = 'agentHarbor.server';
/** The task label naming the executor that server placed the session on. */
const EXECUTOR_LABEL = 'agentHarbor.executorId';

/** Workspaces inside a VM or a container: not covered (the spec's "Devcontainers"). */
const BOXED_PROVIDERS = new Set(['vm', 'devcontainer']);

/** Host names that are this machine, whatever the session's path is on. */
function isLoopback(hostname: string): boolean {
  const host = hostname.replace(/^\[|\]$/g, '').toLowerCase();
  return host === 'localhost' || host === '::1' || /^127\./.test(host);
}

/** A host name SSH can be given as a destination: no option, user or port. */
const SAFE_HOST = /^[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?$/;

/** One entry of `GET /api/v1/fleet/servers`. */
export interface FleetServerEntry {
  name: string;
  url: string;
  state?: string;
}

/** Where the editor opens. */
export type EditorTarget =
  | { kind: 'local'; path: string }
  | { kind: 'remote'; destination: string; path: string }
  /** The folder is withheld or not known; `destination` is the machine, when there is one. */
  | { kind: 'path-unknown'; destination: string | null }
  | { kind: 'error'; message: string };

function record(value: unknown): Record<string, unknown> {
  return typeof value === 'object' && value !== null ? (value as Record<string, unknown>) : {};
}

function text(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : undefined;
}

/** An absolute path with no control character, else undefined. */
function workspacePath(value: unknown): string | undefined {
  const path = text(value);
  if (!path || !path.startsWith('/')) return undefined;
  // eslint-disable-next-line no-control-regex
  if (/[\u0000-\u001f\u007f]/.test(path)) return undefined;
  return path;
}

/**
 * Where the session's workspace is, from the session the daemon returned
 * (`GET /api/v1/sessions/<id>`) and the connected servers.
 */
export function resolveEditorTarget(
  session: unknown,
  servers: readonly FleetServerEntry[],
): EditorTarget {
  const workspace = record(record(session).workspace);
  const labels = record(record(record(session).task).labels);
  const server = text(labels[SERVER_LABEL]);
  // The daemon's stand-in for an unreachable hub's session puts the server's
  // catalog name in `host`: that names no machine.
  const host = text(workspace.host);
  const machine = host !== undefined && host !== server ? host : undefined;
  const path = workspacePath(workspace.mountPath);

  const provider = text(workspace.snapshotProvider);
  if (provider && BOXED_PROVIDERS.has(provider)) {
    return {
      kind: 'error',
      message:
        'Agent Harbor cannot open a session that runs in a VM or a container in an editor yet.',
    };
  }

  if (!server && !machine) {
    return path ? { kind: 'local', path } : { kind: 'path-unknown', destination: null };
  }

  let destination: string;
  if (machine) {
    if (!SAFE_HOST.test(machine)) {
      return { kind: 'error', message: `The session's machine is not a host name: ${machine}` };
    }
    destination = machine;
  } else {
    const executor = text(labels[EXECUTOR_LABEL]);
    if (executor) {
      // The folder is on the executor's machine, not the server's.
      return {
        kind: 'error',
        message: `The session ran on ${server}'s executor ${executor}, whose host Agent Harbor does not know.`,
      };
    }
    const entry = servers.find(candidate => candidate.name === server);
    if (!entry) {
      return {
        kind: 'error',
        message: `The session is on ${server}, which this machine is not connected to.`,
      };
    }
    let hostname: string;
    try {
      hostname = new URL(entry.url).hostname;
    } catch {
      return { kind: 'error', message: `The URL of ${server} is not valid: ${entry.url}` };
    }
    if (isLoopback(hostname)) {
      return {
        kind: 'error',
        message: `${server} is reached through this machine (${hostname}), so its host is not known.`,
      };
    }
    if (!SAFE_HOST.test(hostname)) {
      return { kind: 'error', message: `The host of ${server} is not a host name: ${hostname}` };
    }
    destination = hostname;
  }
  return path ? { kind: 'remote', destination, path } : { kind: 'path-unknown', destination };
}

function encodePath(path: string): string {
  return path
    .split('/')
    .map(segment => encodeURIComponent(segment))
    .join('/');
}

/** The URL that opens `target` in `editor`. */
export function editorUrl(
  editor: EditorId,
  target: Extract<EditorTarget, { kind: 'local' | 'remote' }>,
): string {
  const { scheme } = EDITOR_BY_ID.get(editor)!;
  const path = encodePath(target.path);
  if (target.kind === 'local') {
    return `${scheme}://file${path}${path.endsWith('/') ? '' : '/'}`;
  }
  return `${scheme}://vscode-remote/ssh-remote+${target.destination}${path}`;
}

/** What the app provides: the daemon, the OS and the user. */
export interface EditorLaunchDeps {
  /** GET a path on the app's WebUI origin; throws on a non-2xx answer. */
  getJson(path: string): Promise<unknown>;
  /** PUT a JSON body to a path on the app's WebUI origin. */
  putJson(path: string, body: unknown): Promise<void>;
  /** Open a URL with the OS (`shell.openExternal`). */
  openExternal(url: string): Promise<void>;
  /** The editors with a registered URL handler on this machine. */
  installedEditors(): EditorId[];
  /** Ask which editor to use; null when the user cancels. */
  askEditor(installed: EditorId[]): Promise<EditorId | null>;
  /** Show a message with buttons; resolves to the index of the button pressed. */
  showMessage(message: string, buttons: string[]): Promise<number>;
  copyText(text: string): void;
  /** Show the session's task page in the app. */
  openTaskPage(sessionId: string): void;
}

export interface EditorLinkRequest {
  sessionId: string;
  ide: EditorRequest;
}

export type EditorLaunchOutcome =
  | { kind: 'opened'; url: string }
  | { kind: 'cancelled' }
  | { kind: 'path-unknown' }
  | { kind: 'failed'; message: string };

async function fail(deps: EditorLaunchDeps, message: string): Promise<EditorLaunchOutcome> {
  await deps.showMessage(message, ['Close']);
  return { kind: 'failed', message };
}

/** The editor to use: the link's, the stored preference, or the user's answer (stored). */
async function chooseEditor(
  request: EditorRequest,
  deps: EditorLaunchDeps,
): Promise<EditorId | 'cancelled' | 'none-installed'> {
  if (request !== 'ask') return request;
  try {
    const stored = record(await deps.getJson('/api/v1/user/preferences')).open_ide_preference;
    if (isEditorId(stored)) return stored;
  } catch (error) {
    console.warn('[open-in-editor] Could not read the editor preference:', error);
  }
  const installed = deps.installedEditors();
  if (installed.length === 0) return 'none-installed';
  const answer = await deps.askEditor(installed);
  if (!answer) return 'cancelled';
  try {
    await deps.putJson('/api/v1/user/preferences', { open_ide_preference: answer });
  } catch (error) {
    // The editor still opens; the user is asked again next time.
    console.warn('[open-in-editor] Could not store the editor preference:', error);
  }
  return answer;
}

/** Open the session of an `agent-harbor://task/<id>?ide=…` link in an editor. */
export async function openSessionInEditor(
  request: EditorLinkRequest,
  deps: EditorLaunchDeps,
): Promise<EditorLaunchOutcome> {
  let session: unknown;
  try {
    session = await deps.getJson(`/api/v1/sessions/${encodeURIComponent(request.sessionId)}`);
  } catch (error) {
    return fail(deps, `Agent Harbor could not read session ${request.sessionId}: ${String(error)}`);
  }

  const labels = record(record(record(session).task).labels);
  // A session from a connected server may need that server's host.
  const needsServers = Boolean(text(labels[SERVER_LABEL]));
  let servers: FleetServerEntry[] = [];
  if (needsServers) {
    try {
      const listed = record(await deps.getJson('/api/v1/fleet/servers')).servers;
      servers = Array.isArray(listed) ? (listed as FleetServerEntry[]) : [];
    } catch (error) {
      return fail(deps, `Agent Harbor could not list the connected servers: ${String(error)}`);
    }
  }

  const target = resolveEditorTarget(session, servers);
  if (target.kind === 'error') return fail(deps, target.message);
  if (target.kind === 'path-unknown') {
    if (target.destination === null) {
      const pressed = await deps.showMessage(
        'Agent Harbor does not know the workspace folder of this session.',
        ['Open task page', 'Close'],
      );
      if (pressed === 0) deps.openTaskPage(request.sessionId);
      return { kind: 'path-unknown' };
    }
    const pressed = await deps.showMessage(
      `${target.destination} does not share the workspace folder of this session.`,
      ['Copy SSH command', 'Open task page', 'Close'],
    );
    if (pressed === 0) deps.copyText(`ssh ${target.destination}`);
    if (pressed === 1) deps.openTaskPage(request.sessionId);
    return { kind: 'path-unknown' };
  }

  const editor = await chooseEditor(request.ide, deps);
  if (editor === 'cancelled') return { kind: 'cancelled' };
  if (editor === 'none-installed') {
    return fail(
      deps,
      'Agent Harbor found no editor to open the session in: install VS Code, Cursor or Windsurf.',
    );
  }

  const url = editorUrl(editor, target);
  try {
    await deps.openExternal(url);
  } catch (error) {
    return fail(deps, `${EDITOR_BY_ID.get(editor)!.label} did not open: ${String(error)}`);
  }
  return { kind: 'opened', url };
}

/**
 * Runs editor links on the app's WebUI origin. A link that arrives before the
 * app knows its WebUI (a link that launched the app) waits for it; when
 * several wait, the newest wins, as for the window's routes.
 */
export class EditorLinkDispatcher {
  private base: string | null = null;
  private pending: EditorLinkRequest | null = null;
  private expiry: ReturnType<typeof setTimeout> | null = null;

  /**
   * @param launch - runs a link on the WebUI's origin
   * @param expired - a waiting link gave up: the WebUI did not come up within
   *   `waitLimitMs` (the user is told)
   */
  constructor(
    private readonly launch: (
      request: EditorLinkRequest,
      webuiBase: string,
    ) => Promise<EditorLaunchOutcome>,
    private readonly expired: (request: EditorLinkRequest) => void = () => {},
    private readonly waitLimitMs = 60_000,
  ) {}

  /** Handle one editor link: now, or once the WebUI is known. */
  open(request: EditorLinkRequest): 'started' | 'queued' {
    if (this.base === null) {
      this.pending = request;
      if (this.expiry) clearTimeout(this.expiry);
      this.expiry = setTimeout(() => {
        this.expiry = null;
        const waiting = this.pending;
        this.pending = null;
        if (waiting) this.expired(waiting);
      }, this.waitLimitMs);
      return 'queued';
    }
    void this.run(request, this.base);
    return 'started';
  }

  /** The app's WebUI is at `webuiUrl`; a waiting link runs now. */
  webuiReady(webuiUrl: string): void {
    try {
      this.base = new URL(webuiUrl).origin;
    } catch {
      return;
    }
    if (this.expiry) clearTimeout(this.expiry);
    this.expiry = null;
    const request = this.pending;
    this.pending = null;
    if (request) void this.run(request, this.base);
  }

  private async run(request: EditorLinkRequest, base: string): Promise<void> {
    try {
      const outcome = await this.launch(request, base);
      console.log(`[open-in-editor] ${request.sessionId}: ${JSON.stringify(outcome)}`);
    } catch (error) {
      console.error(`[open-in-editor] ${request.sessionId} failed:`, error);
    }
  }
}
