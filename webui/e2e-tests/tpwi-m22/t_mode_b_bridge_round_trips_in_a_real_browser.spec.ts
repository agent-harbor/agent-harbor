/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * **TPWI M22, closing M21 residual 3** —
 * `t_mode_b_bridge_round_trips_in_a_real_browser`.
 *
 * # What M21 had, and what it did not
 *
 * M21 discharged M14 residual 4's load-bearing half: a real RFC 6455 socket,
 * real frames, a chunk *parsed out of bytes* on the far side, and a pause
 * observed by the reactor's own wall-clock timer. The relay↔page hop was a
 * **second real socket** rather than a shared queue, deliberately, because a
 * shared `VecDeque` would let both ends hold the same `ResultChunk` value.
 *
 * What it was **not** is a browser `window.postMessage`: no structured clone, no
 * `MessageEvent.origin`, no `event.source`, no `MessagePort`, no browser event
 * loop — because a Rust crate has none of those. M21 said so rather than
 * glossing it, and assigned the browser run here.
 *
 * # What the real browser buys, and therefore what is asserted
 *
 * Exactly one thing: the result can be asserted **from the in-page handler's own
 * record**. The client already believes it got an answer — M21 proves that over
 * a real socket — so moving the assertion to the far end is the only new
 * evidence a browser produces. So the decisive assertion reads
 * `window.__ahInPageRecord` **inside the iframe's own JavaScript context**, and
 * the Node-side client's view is a corroboration rather than the subject.
 *
 * # The path, hop by hop
 *
 * ```text
 *   agent MCP client (in-process)
 *        │
 *        ▼
 *   relay  ──real RFC 6455 WebSocket──►  embed iframe (separate browsing context)
 *        ▲                                     │
 *        │                      real MessageChannel port + structured clone
 *        │                                     ▼
 *        └──────real RFC 6455 frames──── in-page MCP server
 * ```
 *
 * The agent-client hop is in-process and that is stated rather than implied:
 * M21's `t_mode_b_bridge_round_trips_over_a_real_socket` drives it over a real
 * socket already, and nothing about the browser's message plumbing involves it.
 *
 * # The negative control
 *
 * A host-page `window.postMessage` carrying a **well-formed** command, refused
 * because it did not arrive on the bound session port. Well-formed matters: a
 * malformed message would be refused by the schema and would say nothing about
 * the port binding, which is the control under test. And the positive control on
 * the same axis is the accepted call through the port — without it, "the
 * injection was refused" is equally consistent with an in-page server that
 * refuses everything.
 */

import { expect, test } from '@playwright/test';

import { RELAY_SUBPROTOCOL, startRelay } from './relay';

/** The `tool_manifest_hash` the page must claim. */
const MANIFEST_HASH = 'sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0';

/** The host page: it creates the iframe and owns NO part of the protocol. */
const HOST_PAGE = `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>host</title></head>
<body>
<h1>third-party host page</h1>
<iframe id="embed" src="/embed.html" width="320" height="120"></iframe>
<script>
  // The host page's ONLY capability in this run is the injection attempt the
  // negative control needs. It deliberately holds no port: a host page that was
  // handed one would be a host page inside the trust boundary, which is the
  // arrangement the protocol exists to prevent.
  window.__ahInjectWellFormedCommand = function (hash) {
    var frame = document.getElementById('embed');
    frame.contentWindow.postMessage(
      {
        type: 'ah.tool.call',
        id: 'injected-1',
        tool: 'read_doc',
        arguments: JSON.stringify({ id: 'injected' }),
        tool_manifest_hash: hash,
      },
      '*'
    );
  };
</script>
</body>
</html>
`;

/**
 * The embed iframe: the relay client, the port handshake, and the in-page MCP
 * server behind it.
 *
 * Two contexts inside one document, connected by a **real `MessageChannel`**:
 * the transport half owns `port1` and the in-page MCP server owns `port2`, so a
 * command that did not arrive on `port2` has not reached the server at all. That
 * is the browser-native form of M21's "the platform-authenticated session
 * channel is the only accepted source", and it is why the injection below is
 * refused by *structure* rather than by a check.
 */
const EMBED_PAGE = `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>embed</title></head>
<body>
<script>
(function () {
  // The in-page MCP server's OWN record. The decisive assertion reads this,
  // inside this context, rather than the client's view of the answer.
  window.__ahInPageRecord = { handled: [], refused: [], results: [] };

  var channel = new MessageChannel();
  var transportPort = channel.port1;
  var serverPort = channel.port2;

  // ---- The in-page MCP server, behind its own port -------------------
  serverPort.onmessage = function (event) {
    var message = event.data;
    if (!message || message.type !== 'ah.tool.call') {
      window.__ahInPageRecord.refused.push({
        why: 'not a tool call',
        type: message && message.type,
      });
      return;
    }
    if (message.tool !== 'read_doc') {
      window.__ahInPageRecord.refused.push({ why: 'unregistered tool', tool: message.tool });
      return;
    }
    var args = {};
    try {
      args = JSON.parse(message.arguments);
    } catch (error) {
      window.__ahInPageRecord.refused.push({ why: 'arguments are not JSON' });
      return;
    }
    // The handler sees arguments PARSED OUT OF a structured-cloned message that
    // crossed a real port, which is the whole point of the residual.
    var payload = JSON.stringify({ document: 'contents-of-' + args.id });
    window.__ahInPageRecord.handled.push({ id: message.id, tool: message.tool, arg: args.id });
    window.__ahInPageRecord.results.push({ id: message.id, payload: payload });
    serverPort.postMessage({ type: 'ah.tool.result', id: message.id, payload: payload, final: true });
  };
  serverPort.start();

  // ---- A host-page postMessage reaches the WINDOW, never the port ----
  //
  // Recorded rather than ignored, so the refusal is observable and an operator
  // reads which transport tried. The record is what the negative control
  // asserts; the in-page server's own record must stay empty.
  window.__ahWindowMessages = [];
  window.addEventListener('message', function (event) {
    window.__ahWindowMessages.push({
      origin: event.origin,
      hasSource: event.source !== null,
      type: event.data && event.data.type,
      id: event.data && event.data.id,
      // The structural fact: a window message carries no port, so it cannot
      // reach the in-page server, which only listens on \`port2\`.
      portsTransferred: event.ports ? event.ports.length : 0,
    });
  });

  // ---- The relay client, over a REAL WebSocket -----------------------
  var socket = new WebSocket(
    (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/tp/acme-docs/relay',
    '${RELAY_SUBPROTOCOL}'
  );
  window.__ahSocketState = { opened: false, frames: 0, subprotocol: null };
  socket.onopen = function () {
    window.__ahSocketState.opened = true;
    window.__ahSocketState.subprotocol = socket.protocol;
  };
  socket.onmessage = function (event) {
    window.__ahSocketState.frames += 1;
    var message = JSON.parse(event.data);
    if (message.method !== 'tools/call') return;
    // Across the port, by the transport half. Structured clone happens here.
    transportPort.postMessage({
      type: 'ah.tool.call',
      id: message.id,
      tool: message.params.name,
      arguments: JSON.stringify(message.params.arguments),
      tool_manifest_hash: message.params.tool_manifest_hash,
    });
  };
  transportPort.onmessage = function (event) {
    var result = event.data;
    if (!result || result.type !== 'ah.tool.result') return;
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        id: result.id,
        result: { payload: result.payload, final: result.final },
      })
    );
  };
  transportPort.start();
})();
</script>
</body>
</html>
`;

test('t_mode_b_bridge_round_trips_in_a_real_browser', async ({ page }) => {
  const relay = await startRelay({
    '/host.html': { body: HOST_PAGE, type: 'text/html; charset=utf-8' },
    '/embed.html': { body: EMBED_PAGE, type: 'text/html; charset=utf-8' },
  });
  try {
    await page.goto(`${relay.origin}/host.html`);
    const embed = page.frameLocator('#embed');
    // The iframe's own context, by handle, so every assertion below runs INSIDE
    // the embed rather than being reported by the host.
    const frame = page.frames().find(candidate => candidate.url().endsWith('/embed.html'));
    expect(frame, 'the embed iframe loaded').toBeTruthy();
    await expect(embed.locator('body')).toBeAttached();

    // ---- The real WebSocket is up, with the real subprotocol ----------
    await expect
      .poll(async () => frame!.evaluate(() => (window as any).__ahSocketState?.opened === true), {
        timeout: 30_000,
        message: 'the embed iframe opened a real WebSocket to the relay',
      })
      .toBe(true);
    expect(relay.observations.upgraded, 'the relay admitted the upgrade').toBe(true);
    expect(relay.observations.requestedSubprotocol).toBe(RELAY_SUBPROTOCOL);
    expect(
      await frame!.evaluate(() => (window as any).__ahSocketState.subprotocol),
      'the browser negotiated the relay subprotocol',
    ).toBe(RELAY_SUBPROTOCOL);

    // ---- The round trip ------------------------------------------------
    relay.call('call-browser-1', 'read_doc', { id: 'alpha' }, MANIFEST_HASH);
    const reply = await relay.waitForPageMessage(
      message => message.id === 'call-browser-1' && message.result !== undefined,
    );

    // THE DECISIVE ASSERTION: the in-page handler's OWN record, read inside the
    // iframe. The client's view is checked afterwards as corroboration.
    const record = await frame!.evaluate(() => (window as any).__ahInPageRecord);
    expect(record.handled, 'the in-page MCP server handled exactly one call').toHaveLength(1);
    expect(record.handled[0]).toMatchObject({
      id: 'call-browser-1',
      tool: 'read_doc',
      arg: 'alpha',
    });
    expect(record.refused, 'the accepted call must produce no refusal').toHaveLength(0);
    expect(JSON.parse(record.results[0].payload)).toMatchObject({
      document: 'contents-of-alpha',
    });

    // Corroboration from the client end, which is what M21 could already show.
    const result = reply.result as { payload: string; final: boolean };
    expect(JSON.parse(result.payload)).toMatchObject({ document: 'contents-of-alpha' });
    expect(result.final).toBe(true);
    expect(relay.observations.refusals, 'the happy path produces no relay refusal').toEqual([]);

    // ---- The NEGATIVE CONTROL: a host-page postMessage -----------------
    //
    // Well-formed, and carrying the right manifest hash, so the only thing
    // wrong with it is where it arrived. The in-page server listens on `port2`
    // and a `window.postMessage` transfers no port, so the command cannot reach
    // it — a structural refusal rather than a check that could be deleted.
    await page.evaluate(hash => (window as any).__ahInjectWellFormedCommand(hash), MANIFEST_HASH);
    await expect
      .poll(
        async () =>
          (await frame!.evaluate(() => (window as any).__ahWindowMessages.length)) as number,
        { timeout: 10_000, message: 'the injected window message was observed' },
      )
      .toBeGreaterThan(0);
    const windowMessages = await frame!.evaluate(() => (window as any).__ahWindowMessages);
    const injected = windowMessages.find((message: { id?: string }) => message.id === 'injected-1');
    expect(injected, 'the injected command reached the window').toBeTruthy();
    expect(injected.type).toBe('ah.tool.call');
    expect(injected.portsTransferred, 'a window message transfers no port').toBe(0);
    expect(injected.origin, 'a real MessageEvent carries an origin').toBe(relay.origin);
    expect(injected.hasSource, 'a real MessageEvent carries event.source').toBe(true);

    // ...and the in-page MCP server's own record is UNCHANGED: still one
    // handled call and no refusal, because the injection never reached it.
    const after = await frame!.evaluate(() => (window as any).__ahInPageRecord);
    expect(after.handled, 'the injected command must not be handled').toHaveLength(1);
    expect(after.handled[0].id).toBe('call-browser-1');
    expect(
      relay.observations.fromPage.filter(
        message => (message as { id?: string }).id === 'injected-1',
      ),
      'no result for the injected id may reach the relay',
    ).toHaveLength(0);

    // ---- And the port still works, so the refusal is about the port ----
    relay.call('call-browser-2', 'read_doc', { id: 'beta' }, MANIFEST_HASH);
    await relay.waitForPageMessage(
      message => message.id === 'call-browser-2' && message.result !== undefined,
    );
    const final = await frame!.evaluate(() => (window as any).__ahInPageRecord);
    expect(
      final.handled,
      'the bound port still delivers, so the refusal was about the port',
    ).toHaveLength(2);
    expect(final.handled[1].arg).toBe('beta');
  } finally {
    await relay.close();
  }
});
