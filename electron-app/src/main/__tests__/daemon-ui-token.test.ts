/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the Electron GUI's daemon credential (`daemon-ui-token.ts`, SDS5).
 *
 * Mock justification: `WebRequest` is replaced by a one-method fake that
 * captures the installed listener, because the header logic does not depend on
 * Electron and these tests run under plain Node; the command runner is
 * replaced by a recorder so the test checks the exact `ah` invocation without
 * starting a daemon. The real `ah webui --gui-token` against a real daemon,
 * and the daemon's acceptance of the token, are tested end to end in
 * `crates/ah-cli/tests/daemon_rest.rs` (`webui_credentials_*`) and
 * `crates/ah-rest-server/tests/data_endpoint_auth.rs`. All tokens here are
 * invented fixtures.
 */

import { test, expect } from '@playwright/test';
import {
  type GuiCredential,
  type HeaderHook,
  dataEndpointPatterns,
  guiTokenWithWebuiUrlEnabled,
  installDaemonAuthorization,
  isDataEndpointRequest,
  obtainGuiCredential,
  parseGuiTokenOutput,
} from '../daemon-ui-token';

const CREDENTIAL: GuiCredential = {
  url: 'http://127.0.0.1:3001/',
  token: 'invented-gui-token',
};

/** The web contents id of the GUI's window in these tests (invented). */
const GUI_WEB_CONTENTS_ID = 7;

/** A fake `WebRequest` that records the filter and the listener. */
function fakeHook(): {
  hook: HeaderHook;
  filter: () => { urls: string[] } | null;
  /** Sends a request from `from` (by default the GUI's window). */
  send: (
    url: string,
    headers?: Record<string, string>,
    from?: { webContentsId?: number; method?: string },
  ) => Record<string, string>;
} {
  let filter: { urls: string[] } | null = null;
  let listener: Parameters<HeaderHook['onBeforeSendHeaders']>[1] | null = null;
  return {
    hook: {
      onBeforeSendHeaders(f, l) {
        filter = f;
        listener = l;
      },
    },
    filter: () => filter,
    send(url, headers = {}, from = { webContentsId: GUI_WEB_CONTENTS_ID }) {
      let result: Record<string, string> | null = null;
      if (!listener) throw new Error('no listener installed');
      listener({ url, method: 'GET', requestHeaders: headers, ...from }, response => {
        result = response.requestHeaders;
      });
      if (!result) throw new Error('the listener did not call back');
      return result;
    },
  };
}

test.describe('parseGuiTokenOutput', () => {
  test('reads the JSON line `ah webui --gui-token` prints', () => {
    expect(
      parseGuiTokenOutput(
        'log noise\n{"url":"http://127.0.0.1:3001/","token":"invented-gui-token"}\n',
      ),
    ).toEqual(CREDENTIAL);
    expect(parseGuiTokenOutput('{"url":"http://localhost:4000","token":"t"}').url).toBe(
      'http://localhost:4000/',
    );
  });

  test('refuses output that is not a loopback credential, without echoing it', () => {
    for (const output of [
      '',
      'no json here',
      '{"url":"http://127.0.0.1:3001/"}',
      '{"url":"http://127.0.0.1:3001/","token":""}',
      '{"url":"http://192.0.2.7:3001/","token":"invented-secret"}',
      '{"url":"https://127.0.0.1:3001/","token":"invented-secret"}',
      '{"url":"not a url","token":"invented-secret"}',
      '{not json',
    ]) {
      let message = '';
      try {
        parseGuiTokenOutput(output);
      } catch (error) {
        message = (error as Error).message;
      }
      expect(message, output).not.toBe('');
      expect(message, output).not.toContain('invented-secret');
    }
  });
});

test.describe('obtainGuiCredential', () => {
  test('asks the bundled ah for a GUI token on loopback', async () => {
    const calls: Array<{ program: string; args: string[] }> = [];
    const credential = await obtainGuiCredential('/opt/ah/bin/ah', async (program, args) => {
      calls.push({ program, args });
      return '{"url":"http://127.0.0.1:3001/","token":"invented-gui-token"}\n';
    });
    expect(credential).toEqual(CREDENTIAL);
    expect(calls).toEqual([
      { program: '/opt/ah/bin/ah', args: ['webui', '--host', '127.0.0.1', '--gui-token'] },
    ]);
  });
});

test.describe('installDaemonAuthorization', () => {
  test('targets only the daemon data endpoints', () => {
    expect(dataEndpointPatterns(CREDENTIAL)).toEqual([
      'http://127.0.0.1:3001/api/v1/chat-history*',
      'http://127.0.0.1:3001/api/v1/account-limits*',
      'http://127.0.0.1:3001/api/v1/auth/step-up*',
      'http://127.0.0.1:3001/api/v1/audit/data-sources*',
      'http://127.0.0.1:3001/api/v1/credentials*',
      'http://127.0.0.1:3001/api/v1/fleet/balance*',
      'http://127.0.0.1:3001/api/v1/fleet/events*',
      'http://127.0.0.1:3001/api/v1/notifications*',
      'http://127.0.0.1:3001/api/v1/proposals*',
    ]);
    // SDS6: the step-up and audit routes take the token too.
    for (const url of [
      'http://127.0.0.1:3001/api/v1/auth/step-up',
      'http://127.0.0.1:3001/api/v1/auth/step-up/passphrase',
      'http://127.0.0.1:3001/api/v1/audit/data-sources?limit=5',
    ]) {
      expect(isDataEndpointRequest(CREDENTIAL, url), url).toBe(true);
    }
    expect(isDataEndpointRequest(CREDENTIAL, 'http://127.0.0.1:3001/api/v1/chat-history')).toBe(
      true,
    );
    expect(
      isDataEndpointRequest(CREDENTIAL, 'http://127.0.0.1:3001/api/v1/chat-history/sessions?q=x'),
    ).toBe(true);
    for (const url of [
      'http://127.0.0.1:3001/api/v1/chat-historyx',
      'http://127.0.0.1:3001/api/v1/account-limitsx',
      'http://127.0.0.1:3002/api/v1/account-limits',
      // Dot segments, plain or percent-encoded, are resolved by the URL parser
      // before the prefix is compared, so they cannot climb out of the tree.
      'http://127.0.0.1:3001/api/v1/account-limits/../sessions',
      'http://127.0.0.1:3001/api/v1/account-limits/%2e%2e/sessions',
      'http://127.0.0.1:3001/api/v1/account-limits-admin',
      'http://127.0.0.1:3001/api/v1/sessions',
      'http://127.0.0.1:3001/api/v1/auth/step-upx',
      'http://127.0.0.1:3001/api/v1/auth/ui-login',
      'http://127.0.0.1:3002/api/v1/chat-history/sessions',
      'http://example.test/api/v1/chat-history/sessions',
      'not a url',
    ]) {
      expect(isDataEndpointRequest(CREDENTIAL, url), url).toBe(false);
    }
  });

  test('adds the token to data-endpoint requests and nowhere else', () => {
    const fake = fakeHook();
    installDaemonAuthorization(fake.hook, CREDENTIAL, GUI_WEB_CONTENTS_ID);
    expect(fake.filter()).toEqual({
      urls: [
        'http://127.0.0.1:3001/api/v1/chat-history*',
        'http://127.0.0.1:3001/api/v1/account-limits*',
        'http://127.0.0.1:3001/api/v1/auth/step-up*',
        'http://127.0.0.1:3001/api/v1/audit/data-sources*',
        'http://127.0.0.1:3001/api/v1/credentials*',
        'http://127.0.0.1:3001/api/v1/fleet/balance*',
        'http://127.0.0.1:3001/api/v1/fleet/events*',
        'http://127.0.0.1:3001/api/v1/notifications*',
        'http://127.0.0.1:3001/api/v1/proposals*',
      ],
    });

    expect(
      fake.send('http://127.0.0.1:3001/api/v1/chat-history/sessions/s1', { Accept: 'x' }),
    ).toEqual({ Accept: 'x', Authorization: 'AhUiToken invented-gui-token' });

    // A pattern match that is not a data endpoint (a longer path segment)
    // gets nothing.
    expect(fake.send('http://127.0.0.1:3001/api/v1/chat-historyx')).toEqual({});

    // A request that already authenticates keeps its own credential.
    expect(
      fake.send('http://127.0.0.1:3001/api/v1/chat-history/status', {
        authorization: 'AhSessionToken other',
      }),
    ).toEqual({ authorization: 'AhSessionToken other' });
  });

  test('signs in the person on the notification surface (handoff answers), from the GUI window only', () => {
    const fake = fakeHook();
    installDaemonAuthorization(fake.hook, CREDENTIAL, GUI_WEB_CONTENTS_ID);
    for (const url of [
      'http://127.0.0.1:3001/api/v1/notifications?recipient_user=me',
      'http://127.0.0.1:3001/api/v1/notifications/0190f3a4-0000-7000-8000-000000000000',
      'http://127.0.0.1:3001/api/v1/notifications/0190f3a4-0000-7000-8000-000000000000/respond',
    ]) {
      expect(isDataEndpointRequest(CREDENTIAL, url, 'POST'), url).toBe(true);
      expect(fake.send(url), url).toEqual({ Authorization: 'AhUiToken invented-gui-token' });
      // A browser-automation window in the same session is not signed in.
      expect(fake.send(url, {}, { webContentsId: GUI_WEB_CONTENTS_ID + 1 }), url).toEqual({});
    }
    for (const url of [
      'http://127.0.0.1:3001/api/v1/notificationsx',
      'http://127.0.0.1:3001/api/v1/notification-routes',
      'http://127.0.0.1:3002/api/v1/notifications',
    ]) {
      expect(isDataEndpointRequest(CREDENTIAL, url, 'POST'), url).toBe(false);
    }
  });

  // Operator decision Q: the GUI decides a connector proposal with its token,
  // on the two decision POSTs only, and only from the GUI window. Falsified by
  // dropping `isProposalDecision` from `isDataEndpointRequest`.
  test('signs the connector proposal decisions, and no other proposal request', () => {
    const fake = fakeHook();
    installDaemonAuthorization(fake.hook, CREDENTIAL, GUI_WEB_CONTENTS_ID);
    const signed = { Authorization: 'AhUiToken invented-gui-token' };
    for (const url of [
      'http://127.0.0.1:3001/api/v1/proposals/prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B/approve',
      'http://127.0.0.1:3001/api/v1/proposals/prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B/reject',
    ]) {
      expect(isDataEndpointRequest(CREDENTIAL, url, 'POST'), url).toBe(true);
      expect(fake.send(url, {}, { webContentsId: GUI_WEB_CONTENTS_ID, method: 'POST' })).toEqual(
        signed,
      );
      expect(
        fake.send(url, {}, { webContentsId: GUI_WEB_CONTENTS_ID + 1, method: 'POST' }),
      ).toEqual({});
      // Not a decision unless it is a POST.
      expect(isDataEndpointRequest(CREDENTIAL, url, 'GET'), url).toBe(false);
    }
    for (const url of [
      'http://127.0.0.1:3001/api/v1/proposals',
      'http://127.0.0.1:3001/api/v1/proposals/prop_01',
      'http://127.0.0.1:3001/api/v1/proposals//approve',
      'http://127.0.0.1:3001/api/v1/proposals/prop_01/approve/x',
      'http://127.0.0.1:3001/api/v1/proposals/prop_01/execute',
      'http://127.0.0.1:3001/api/v1/proposalsx/prop_01/approve',
      'http://127.0.0.1:3002/api/v1/proposals/prop_01/approve',
    ]) {
      expect(isDataEndpointRequest(CREDENTIAL, url, 'POST'), url).toBe(false);
    }
  });

  test('signs in only the GUI window, not other web contents in the session', () => {
    const fake = fakeHook();
    installDaemonAuthorization(fake.hook, CREDENTIAL, GUI_WEB_CONTENTS_ID);
    const url = 'http://127.0.0.1:3001/api/v1/chat-history/sessions/s1';
    // Control: the same request from the GUI's window is signed in.
    expect(fake.send(url)).toEqual({ Authorization: 'AhUiToken invented-gui-token' });
    // A browser-automation window sharing the session, and a request Electron
    // attributes to no web contents, get nothing.
    expect(fake.send(url, {}, { webContentsId: GUI_WEB_CONTENTS_ID + 1 })).toEqual({});
    expect(fake.send(url, {}, {})).toEqual({});
  });

  // Account-Limits-Dashboard AL5: the dashboard's list and its SSE stream are
  // data endpoints of the `account-limits` source, so the desktop app's GUI
  // window must present its token there too, or it shows the sign-in notice.
  // Falsified by leaving DATA_ENDPOINT_PATH_PREFIXES as ['/api/v1/chat-history'].
  test('daemon-ui-token injects the GUI token for account-limits requests only from the GUI window', () => {
    const fake = fakeHook();
    installDaemonAuthorization(fake.hook, CREDENTIAL, GUI_WEB_CONTENTS_ID);
    const signed = { Authorization: 'AhUiToken invented-gui-token' };
    const list = 'http://127.0.0.1:3001/api/v1/account-limits?sort=availability';
    const events = 'http://127.0.0.1:3001/api/v1/account-limits/events';
    const one = 'http://127.0.0.1:3001/api/v1/account-limits/claude%3Awork-a';

    expect(fake.send(list)).toEqual(signed);
    expect(fake.send(events, { Accept: 'text/event-stream' })).toEqual({
      Accept: 'text/event-stream',
      ...signed,
    });
    expect(fake.send(one)).toEqual(signed);

    // The same requests from another web contents in the session, or from
    // none, carry no token.
    for (const url of [list, events, one]) {
      expect(fake.send(url, {}, { webContentsId: GUI_WEB_CONTENTS_ID + 1 }), url).toEqual({});
      expect(fake.send(url, {}, {}), url).toEqual({});
    }
  });

  // Account-Limits-Dashboard AL11b: the dashboard's Refresh buttons POST to
  // `/api/v1/account-limits/{account_id}/refresh` and
  // `/api/v1/account-limits/refresh`. The whole `account-limits` tree takes
  // the token whatever the method, so the GUI window's refreshes are signed
  // (the browser's cookie is accepted there only with
  // `X-AH-Requested-With: webui`, which the page also sends and which must
  // pass through unchanged). Falsified by moving `/api/v1/account-limits` to
  // READ_ONLY_DATA_ENDPOINT_PATH_PREFIXES (no token on the POSTs).
  test('daemon-ui-token injects the GUI token into account-limits refresh POSTs', () => {
    const fake = fakeHook();
    installDaemonAuthorization(fake.hook, CREDENTIAL, GUI_WEB_CONTENTS_ID);
    const signed = { Authorization: 'AhUiToken invented-gui-token' };
    const one = 'http://127.0.0.1:3001/api/v1/account-limits/claude%3Awork-a/refresh';
    const all = 'http://127.0.0.1:3001/api/v1/account-limits/refresh';
    const page = { 'X-AH-Requested-With': 'webui' };

    for (const url of [one, all]) {
      expect(isDataEndpointRequest(CREDENTIAL, url, 'POST'), url).toBe(true);
      expect(
        fake.send(url, page, { webContentsId: GUI_WEB_CONTENTS_ID, method: 'POST' }),
        url,
      ).toEqual({ ...page, ...signed });
      // Another web contents of the session, or none, posts unsigned.
      expect(
        fake.send(url, page, { webContentsId: GUI_WEB_CONTENTS_ID + 1, method: 'POST' }),
        url,
      ).toEqual(page);
      expect(fake.send(url, page, { method: 'POST' }), url).toEqual(page);
    }
  });

  // Account-Limits-Dashboard AL7: the reads of `/api/v1/credentials` serve the
  // registry's account names, expiry and limit summaries, so the daemon gates
  // its `GET` and `HEAD` requests as data endpoints of the `account-limits`
  // source; the GUI window must present its token there, or the Credentials
  // page shows the sign-in notice. Its actions are not data endpoints and are
  // sent unchanged. Falsified by leaving READ_ONLY_DATA_ENDPOINT_PATH_PREFIXES
  // empty (no token on the reads) or by ignoring the method (a token on the
  // POST).
  test('daemon-ui-token injects the GUI token for credentials reads only', () => {
    const fake = fakeHook();
    installDaemonAuthorization(fake.hook, CREDENTIAL, GUI_WEB_CONTENTS_ID);
    const signed = { Authorization: 'AhUiToken invented-gui-token' };
    const gui = { webContentsId: GUI_WEB_CONTENTS_ID };
    const list = 'http://127.0.0.1:3001/api/v1/credentials';
    const one = 'http://127.0.0.1:3001/api/v1/credentials/claude%3Awork-a';
    const factors = 'http://127.0.0.1:3001/api/v1/credentials/claude%3Awork-a/2fa';

    for (const url of [list, one, factors]) {
      expect(fake.send(url, { 'X-User-Id': 'local-operator' }), url).toEqual({
        'X-User-Id': 'local-operator',
        ...signed,
      });
      expect(fake.send(url, {}, { ...gui, method: 'head' }), url).toEqual(signed);
      expect(isDataEndpointRequest(CREDENTIAL, url, 'GET'), url).toBe(true);
    }

    // Its actions, a read of no known method, a longer path segment, and a
    // read from another web contents carry no token.
    for (const method of ['POST', 'DELETE', 'PUT']) {
      expect(fake.send(`${one}/verify`, {}, { ...gui, method }), method).toEqual({});
      expect(fake.send(one, {}, { ...gui, method }), method).toEqual({});
    }
    expect(isDataEndpointRequest(CREDENTIAL, list)).toBe(false);
    expect(fake.send('http://127.0.0.1:3001/api/v1/credentialsx')).toEqual({});
    expect(fake.send(list, {}, { webContentsId: GUI_WEB_CONTENTS_ID + 1 })).toEqual({});
  });

  // FBAL-M2: the fleet balance and its event stream name the fleet's
  // accounts and their verdicts, so the daemon gates their reads as data
  // endpoints of the `account-limits` source
  // (`ah_rest_server::data_auth::data_endpoint_sources`); without the token
  // the desktop app's fleet pulse reads `401` and shows the balance as
  // unavailable. Only the two trees, and only their reads, take it; the rest
  // of `/api/v1/fleet` does not. Falsified by leaving the two prefixes out of
  // READ_ONLY_DATA_ENDPOINT_PATH_PREFIXES.
  test('daemon-ui-token injects the GUI token for fleet balance reads only', () => {
    const fake = fakeHook();
    installDaemonAuthorization(fake.hook, CREDENTIAL, GUI_WEB_CONTENTS_ID);
    const signed = { Authorization: 'AhUiToken invented-gui-token' };
    const gui = { webContentsId: GUI_WEB_CONTENTS_ID };
    for (const url of [
      'http://127.0.0.1:3001/api/v1/fleet/balance',
      'http://127.0.0.1:3001/api/v1/fleet/balance?detail=accounts',
      'http://127.0.0.1:3001/api/v1/fleet/balance/history',
      'http://127.0.0.1:3001/api/v1/fleet/events',
    ]) {
      expect(isDataEndpointRequest(CREDENTIAL, url, 'GET'), url).toBe(true);
      expect(fake.send(url), url).toEqual(signed);
      expect(fake.send(url, {}, { ...gui, method: 'HEAD' }), url).toEqual(signed);
      expect(fake.send(url, {}, { ...gui, method: 'POST' }), url).toEqual({});
    }
    for (const url of [
      'http://127.0.0.1:3001/api/v1/fleet',
      'http://127.0.0.1:3001/api/v1/fleet/servers',
      'http://127.0.0.1:3001/api/v1/fleet/balancex',
      'http://127.0.0.1:3001/api/v1/fleet/eventsx',
    ]) {
      expect(isDataEndpointRequest(CREDENTIAL, url, 'GET'), url).toBe(false);
    }
  });
});

test.describe("guiTokenWithWebuiUrlEnabled (the Electron tests' seam)", () => {
  test('is honoured in an unpackaged build only', () => {
    const env = { AH_GUI_TOKEN_WITH_WEBUI_URL: '1' };
    expect(guiTokenWithWebuiUrlEnabled(env, false)).toBe(true);
    // A packaged app never signs a WEBUI_URL page's requests with the token.
    expect(guiTokenWithWebuiUrlEnabled(env, true)).toBe(false);
  });

  test('needs exactly 1', () => {
    for (const value of [undefined, '', '0', 'true', 'yes', ' 1']) {
      const env = { AH_GUI_TOKEN_WITH_WEBUI_URL: value };
      expect(guiTokenWithWebuiUrlEnabled(env, false), String(value)).toBe(false);
    }
    expect(guiTokenWithWebuiUrlEnabled({}, false)).toBe(false);
  });
});
