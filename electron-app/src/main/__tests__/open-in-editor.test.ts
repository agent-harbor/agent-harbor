/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * "Open IDE" (AUL-AREQ3, specs/Handling-AH-URL-Scheme.md § "Opening the
 * session's workspace in an editor"). The daemon's answers, the editors'
 * URL handlers and the dialogs are injected: the real ones need a daemon with
 * sessions, installed editors and a display. The session bodies follow what
 * the daemon on m1 answered for a local and for hub sessions (2026-11-06).
 */

import { test, expect } from '@playwright/test';
import {
  EDITORS,
  EditorLinkDispatcher,
  editorUrl,
  openSessionInEditor,
  resolveEditorTarget,
  type EditorId,
  type EditorLaunchDeps,
  type FleetServerEntry,
} from '../open-in-editor';

const SERVERS: FleetServerEntry[] = [
  { name: 'macbook-2012', url: 'http://macbook-2012.home.arpa:39030', state: 'online' },
];

const localSession = {
  id: 'f4c31beb-local',
  workspace: { snapshotProvider: 'in_place', mountPath: '/Users/op/ah/my repo' },
  task: { labels: {} },
};

/** A hub session that ran on the hub itself: no machine named, the hub's path. */
const hubSession = {
  id: 'f46111f5-hub',
  workspace: { snapshotProvider: 'in_place', mountPath: '/srv/work/f46111f5' },
  task: { labels: { 'agentHarbor.server': 'macbook-2012' } },
};

/** A hub session another machine ran and registered, withholding its path. */
const withheldSession = {
  id: '3b9e08bd-withheld',
  workspace: { snapshotProvider: 'in_place', mountPath: '', host: 'nixos-ci-bare-004' },
  task: { labels: { 'agentHarbor.server': 'macbook-2012' } },
  withheld: ['workspace', 'prompt', 'vcs'],
};

/** A hub session another machine ran, path shared. */
const sharedSession = {
  id: '5f9bdbc1-shared',
  workspace: {
    snapshotProvider: 'in_place',
    mountPath: '/home/ci/w/5f9bdbc1',
    host: 'nixos-ci-bare-004',
  },
  task: { labels: { 'agentHarbor.server': 'macbook-2012' } },
};

test.describe('resolveEditorTarget', () => {
  test('a session on this machine opens its folder', () => {
    expect(resolveEditorTarget(localSession, SERVERS)).toEqual({
      kind: 'local',
      path: '/Users/op/ah/my repo',
    });
  });

  test('a hub session opens on the server URL host', () => {
    expect(resolveEditorTarget(hubSession, SERVERS)).toEqual({
      kind: 'remote',
      destination: 'macbook-2012.home.arpa',
      path: '/srv/work/f46111f5',
    });
  });

  test('a session that names the machine that ran it opens there', () => {
    expect(resolveEditorTarget(sharedSession, SERVERS)).toEqual({
      kind: 'remote',
      destination: 'nixos-ci-bare-004',
      path: '/home/ci/w/5f9bdbc1',
    });
  });

  test('a withheld path is reported, with the destination', () => {
    expect(resolveEditorTarget(withheldSession, SERVERS)).toEqual({
      kind: 'path-unknown',
      destination: 'nixos-ci-bare-004',
    });
  });

  test('a server that is not connected opens nothing', () => {
    const target = resolveEditorTarget(hubSession, []);
    expect(target.kind).toBe('error');
  });

  test('an unsafe host or path opens nothing', () => {
    const badHost = {
      ...sharedSession,
      workspace: { mountPath: '/w', host: '-oProxyCommand=evil' },
    };
    expect(resolveEditorTarget(badHost, SERVERS).kind).toBe('error');
    const relative = { ...localSession, workspace: { mountPath: 'relative/path' } };
    expect(resolveEditorTarget(relative, SERVERS).kind).toBe('path-unknown');
    const control = { ...localSession, workspace: { mountPath: '/w/a\nb' } };
    expect(resolveEditorTarget(control, SERVERS).kind).toBe('path-unknown');
  });

  test('a session a hub placed on its executor, with no machine named, opens nothing', () => {
    const placed = {
      ...hubSession,
      task: {
        labels: { 'agentHarbor.server': 'macbook-2012', 'agentHarbor.executorId': 'exec-7' },
      },
    };
    const target = resolveEditorTarget(placed, SERVERS);
    expect(target.kind).toBe('error');
    if (target.kind === 'error') expect(target.message).toMatch(/executor exec-7/);
  });

  test('a host that is only the server name means the server URL host', () => {
    // The daemon's stand-in for a hub session while the hub is unreachable.
    const fallback = {
      ...withheldSession,
      workspace: { mountPath: '', host: 'macbook-2012' },
    };
    expect(resolveEditorTarget(fallback, SERVERS)).toEqual({
      kind: 'path-unknown',
      destination: 'macbook-2012.home.arpa',
    });
  });

  test('VM and devcontainer sessions are not opened', () => {
    for (const snapshotProvider of ['vm', 'devcontainer']) {
      const boxed = {
        id: 'vm-session-01',
        workspace: { snapshotProvider, mountPath: '/tmp/workspace', host: 'vm-1' },
        task: { labels: {} },
      };
      const target = resolveEditorTarget(boxed, SERVERS);
      expect(target.kind).toBe('error');
    }
  });

  test('a server reached on a loopback address opens nothing', () => {
    for (const url of ['http://127.0.0.1:39030', 'http://localhost:39030', 'http://[::1]:39030']) {
      const target = resolveEditorTarget(hubSession, [{ name: 'macbook-2012', url }]);
      expect(target.kind).toBe('error');
    }
  });

  test('a local session without a path reports it as unknown', () => {
    const empty = { ...localSession, workspace: { mountPath: '' } };
    expect(resolveEditorTarget(empty, SERVERS)).toEqual({
      kind: 'path-unknown',
      destination: null,
    });
  });
});

test.describe('editorUrl', () => {
  test('each editor opens a local folder through its own scheme', () => {
    const target = { kind: 'local', path: '/Users/op/ah/my repo' } as const;
    expect(editorUrl('vscode', target)).toBe('vscode://file/Users/op/ah/my%20repo/');
    expect(editorUrl('cursor', target)).toBe('cursor://file/Users/op/ah/my%20repo/');
    expect(editorUrl('windsurf', target)).toBe('windsurf://file/Users/op/ah/my%20repo/');
  });

  test('a remote folder opens through Remote-SSH', () => {
    const target = {
      kind: 'remote',
      destination: 'macbook-2012.home.arpa',
      path: '/srv/w #1',
    } as const;
    expect(editorUrl('vscode', target)).toBe(
      'vscode://vscode-remote/ssh-remote+macbook-2012.home.arpa/srv/w%20%231',
    );
    expect(editorUrl('cursor', target)).toBe(
      'cursor://vscode-remote/ssh-remote+macbook-2012.home.arpa/srv/w%20%231',
    );
  });

  test('every editor has a distinct scheme', () => {
    expect(new Set(EDITORS.map(editor => editor.scheme)).size).toBe(EDITORS.length);
  });
});

interface Recorder {
  deps: EditorLaunchDeps;
  opened: string[];
  stored: unknown[];
  asked: EditorId[][];
  messages: { message: string; buttons: string[] }[];
  copied: string[];
  taskPages: string[];
  fetched: string[];
}

function recorder(options: {
  session?: unknown;
  sessionStatus?: number;
  preference?: string | null;
  installed?: EditorId[];
  answer?: EditorId | null;
  messageAnswer?: number;
}): Recorder {
  const r: Recorder = {
    opened: [],
    stored: [],
    asked: [],
    messages: [],
    copied: [],
    taskPages: [],
    fetched: [],
    deps: undefined as unknown as EditorLaunchDeps,
  };
  r.deps = {
    getJson: async path => {
      r.fetched.push(path);
      if (path.startsWith('/api/v1/sessions/')) {
        if ((options.sessionStatus ?? 200) !== 200) {
          throw new Error(`HTTP ${options.sessionStatus}`);
        }
        return options.session ?? localSession;
      }
      if (path === '/api/v1/fleet/servers') return { servers: SERVERS };
      if (path === '/api/v1/user/preferences') {
        return options.preference ? { open_ide_preference: options.preference } : {};
      }
      throw new Error(`unexpected GET ${path}`);
    },
    putJson: async (path, body) => {
      expect(path).toBe('/api/v1/user/preferences');
      r.stored.push(body);
    },
    openExternal: async url => {
      r.opened.push(url);
    },
    installedEditors: () => options.installed ?? ['vscode', 'cursor'],
    askEditor: async installed => {
      r.asked.push(installed);
      return options.answer ?? null;
    },
    showMessage: async (message, buttons) => {
      r.messages.push({ message, buttons });
      return options.messageAnswer ?? buttons.length - 1;
    },
    copyText: text => {
      r.copied.push(text);
    },
    openTaskPage: id => {
      r.taskPages.push(id);
    },
  };
  return r;
}

test.describe('openSessionInEditor', () => {
  test('the editor the link names is opened, without asking', async () => {
    const r = recorder({ preference: 'vscode' });
    const outcome = await openSessionInEditor(
      { sessionId: localSession.id, ide: 'cursor' },
      r.deps,
    );
    expect(outcome).toEqual({ kind: 'opened', url: 'cursor://file/Users/op/ah/my%20repo/' });
    expect(r.asked).toEqual([]);
    expect(r.stored).toEqual([]);
  });

  test('ask uses the stored preference', async () => {
    const r = recorder({ preference: 'cursor' });
    const outcome = await openSessionInEditor({ sessionId: localSession.id, ide: 'ask' }, r.deps);
    expect(outcome.kind).toBe('opened');
    expect(r.opened).toEqual(['cursor://file/Users/op/ah/my%20repo/']);
    expect(r.asked).toEqual([]);
  });

  test('with no preference the user is asked once and the choice is stored', async () => {
    const r = recorder({ preference: null, installed: ['vscode', 'windsurf'], answer: 'windsurf' });
    const outcome = await openSessionInEditor({ sessionId: localSession.id, ide: 'ask' }, r.deps);
    expect(r.asked).toEqual([['vscode', 'windsurf']]);
    expect(r.stored).toEqual([{ open_ide_preference: 'windsurf' }]);
    expect(outcome).toEqual({ kind: 'opened', url: 'windsurf://file/Users/op/ah/my%20repo/' });
  });

  test('Cancel opens nothing and stores nothing', async () => {
    const r = recorder({ preference: null, answer: null });
    const outcome = await openSessionInEditor({ sessionId: localSession.id, ide: 'ask' }, r.deps);
    expect(outcome.kind).toBe('cancelled');
    expect(r.opened).toEqual([]);
    expect(r.stored).toEqual([]);
  });

  test('with no editor installed the user is told and nothing opens', async () => {
    const r = recorder({ preference: null, installed: [] });
    const outcome = await openSessionInEditor({ sessionId: localSession.id, ide: 'ask' }, r.deps);
    expect(outcome.kind).toBe('failed');
    expect(r.asked).toEqual([]);
    expect(r.opened).toEqual([]);
    expect(r.messages[0]?.message).toMatch(/VS Code, Cursor or Windsurf/);
  });

  test('a hub session opens Remote-SSH on its machine', async () => {
    const r = recorder({ session: sharedSession, preference: 'vscode' });
    const outcome = await openSessionInEditor({ sessionId: sharedSession.id, ide: 'ask' }, r.deps);
    expect(outcome).toEqual({
      kind: 'opened',
      url: 'vscode://vscode-remote/ssh-remote+nixos-ci-bare-004/home/ci/w/5f9bdbc1',
    });
    expect(r.fetched).toContain(`/api/v1/sessions/${sharedSession.id}`);
  });

  test('a withheld path says so and offers the SSH command and the task page', async () => {
    const r = recorder({ session: withheldSession, preference: 'vscode', messageAnswer: 0 });
    const outcome = await openSessionInEditor(
      { sessionId: withheldSession.id, ide: 'ask' },
      r.deps,
    );
    expect(outcome.kind).toBe('path-unknown');
    expect(r.opened).toEqual([]);
    expect(r.messages[0]?.message).toBe(
      'nixos-ci-bare-004 does not share the workspace folder of this session.',
    );
    expect(r.messages[0]?.buttons).toEqual(['Copy SSH command', 'Open task page', 'Close']);
    expect(r.copied).toEqual(['ssh nixos-ci-bare-004']);
  });

  test('the task page button opens the task page', async () => {
    const r = recorder({ session: withheldSession, preference: 'vscode', messageAnswer: 1 });
    await openSessionInEditor({ sessionId: withheldSession.id, ide: 'ask' }, r.deps);
    expect(r.taskPages).toEqual([withheldSession.id]);
  });

  test('a session the daemon does not know is reported', async () => {
    const r = recorder({ sessionStatus: 404, preference: 'vscode' });
    const outcome = await openSessionInEditor(
      { sessionId: 'missing-session', ide: 'vscode' },
      r.deps,
    );
    expect(outcome.kind).toBe('failed');
    expect(r.opened).toEqual([]);
    expect(r.messages[0]?.message).toMatch(/could not read session missing-session/);
  });

  test('an editor that refuses the URL is reported', async () => {
    const r = recorder({ preference: 'vscode' });
    r.deps.openExternal = async () => {
      throw new Error('no application');
    };
    const outcome = await openSessionInEditor(
      { sessionId: localSession.id, ide: 'vscode' },
      r.deps,
    );
    expect(outcome.kind).toBe('failed');
    expect(r.messages[0]?.message).toMatch(/VS Code did not open/);
  });

  test('the session id is encoded in the request path', async () => {
    const r = recorder({ preference: 'vscode' });
    await openSessionInEditor({ sessionId: 'gemini:a@b.c:t1', ide: 'vscode' }, r.deps);
    expect(r.fetched[0]).toBe('/api/v1/sessions/gemini%3Aa%40b.c%3At1');
  });
});

test.describe('EditorLinkDispatcher', () => {
  test('a link whose WebUI never comes up gives up and says so', async () => {
    const runs: string[] = [];
    const expired: string[] = [];
    const dispatcher = new EditorLinkDispatcher(
      async request => {
        runs.push(request.sessionId);
        return { kind: 'cancelled' };
      },
      request => expired.push(request.sessionId),
      20,
    );
    dispatcher.open({ sessionId: 'waiting-session', ide: 'ask' });
    await new Promise(resolve => setTimeout(resolve, 60));
    expect(expired).toEqual(['waiting-session']);
    dispatcher.webuiReady('http://127.0.0.1:3001/');
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(runs).toEqual([]);
  });

  test('a link before the WebUI is known waits for it; the newest wins', async () => {
    const runs: [string, string][] = [];
    const dispatcher = new EditorLinkDispatcher(async (request, base) => {
      runs.push([request.sessionId, base]);
      return { kind: 'cancelled' };
    });
    expect(dispatcher.open({ sessionId: 'first-session', ide: 'ask' })).toBe('queued');
    expect(dispatcher.open({ sessionId: 'second-session', ide: 'ask' })).toBe('queued');
    expect(runs).toEqual([]);
    dispatcher.webuiReady('http://127.0.0.1:3001/tasks');
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(runs).toEqual([['second-session', 'http://127.0.0.1:3001']]);
    expect(dispatcher.open({ sessionId: 'third-session', ide: 'vscode' })).toBe('started');
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(runs[1]).toEqual(['third-session', 'http://127.0.0.1:3001']);
  });
});
