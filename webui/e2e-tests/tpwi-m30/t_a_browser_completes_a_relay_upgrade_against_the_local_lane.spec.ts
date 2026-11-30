/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * **TPWI M30 verification row
 * `t_a_browser_completes_a_relay_upgrade_against_the_local_lane`.**
 *
 * A real Chromium, a real page served from a local `.test` origin over the
 * workspace's real development TLS edge, completing a real RFC 6455 upgrade
 * against the relay contract row the local lane serves. Nothing in this file
 * serves anything: the edge is `infra`'s and the three ingresses are
 * `tpwi-local-lane`'s, brought up by their own committed recipes.
 *
 * # What this row adds that D5's smoke check cannot
 *
 * D5's own entry says so under *What D5 does NOT claim*: *"That a browser
 * completes a flow … That the `relay_ws_upgrade` handshake succeeds through the
 * edge: … the route is mounted and answers, but no socket has been driven
 * through it end to end."* The smoke check probes loopback over plain HTTP and
 * asks only for an answer other than 404/405. Three things it therefore cannot
 * see, and this row does:
 *
 * 1. **The `Origin` the contract requires is a *browser-generated* header.**
 *    `relay/admission.rs` compares it for exact equality against
 *    `REQUIRED_UPGRADE_ORIGIN`, and a browser will not let a page choose it.
 *    So the only way to know a browser can satisfy that check is to have one
 *    do it.
 * 2. **The upgrade crosses nginx.** `dev-edge.sh` configures
 *    `map $http_upgrade $connection_upgrade` and the two `proxy_set_header`
 *    lines once at the listener; whether a 101 actually survives that hop was
 *    not measured before this row.
 * 3. **`ConnectInfo<SocketAddr>` reaches the handler.** `admit` refuses an
 *    upgrade whose peer is unknown — `Refused(500, "no_connect_info")` — before
 *    it looks at anything else, which is why `serve_relay` uses
 *    `into_make_service_with_connect_info::<SocketAddr>()`. A 101 is therefore
 *    only reachable when the peer arrived: the refusal is not a 404 a probe
 *    could mistake for an unmounted route, it is the first branch of the
 *    function. (The counterfactual — the same router served by a plain
 *    `axum::serve` answering `no-peer` — is the control in
 *    `tpwi_m30_origin_ingress`'s `t_every_ingress_serves_with_connect_info`.)
 *
 * # Why a 101 needs no fixture, which is what makes this row runnable at all
 *
 * The contract row is *deliberately unauthenticated*: `decide_upgrade` checks
 * the path grammar, the credential-free grammar, the `Sec-WebSocket-Key`, the
 * replay cache, the `Origin` and the three budgets — and reads no client
 * registry, no grant store and no token ledger. Those are the *first frame*'s
 * inputs (`authenticate_frame`), and the lane's stores are empty by design, so
 * this row stops at the handshake. `relay_upgrade_surface.rs`'s
 * `t_a_well_formed_handshake_is_admitted` proves the same thing in-process
 * against an entirely empty state; what it cannot prove is that a *browser*
 * produces such a handshake, and that the lane and the edge carry it.
 *
 * # The controls, all four in the same test
 *
 * A single "the socket opened" assertion is worth very little: a permissive
 * proxy, a wildcard route or a page that silently fell back to another URL
 * would each satisfy it. So the one positive arm is paired with four negatives
 * that must each FAIL, and each isolates a different reason:
 *
 * | arm | what is changed | what must stop it |
 * |---|---|---|
 * | C1 | the path | the relay router mounts `/tp/{client_id}/relay` and nothing adjacent |
 * | C2 | the subprotocol is omitted | `credential_location` refuses a list that is not exactly `[ah.tp.relay.v1]` — the contract's own admission, not nginx's and not axum's |
 * | C3 | the origin the page is served from (canonical) | the canonical ingress serves no relay route at all |
 * | C4 | the origin the page is served from (callback) | likewise, and it is the origin whose whole purpose is to be same-origin with nothing |
 *
 * C2 is the sharpest: the URL, the hostname, the TLS and the route are
 * identical to the passing arm, and the handshake still must not complete. A
 * pass that survived C2 would mean something other than the contract's
 * admission decision was opening the socket.
 *
 * # Mocks
 *
 * None. The workspace's policy asks for a per-file justification of every mock;
 * there is nothing to justify. The browser is real, the TLS edge is real
 * nginx with the org development leaf, the three ingresses are the lane binary
 * built by its committed recipe, and the relay admission decision is the
 * shipped library's. The lane's stores being empty is not a mock: it is the
 * lane's documented configuration, and the handshake under test consults none
 * of them.
 */

import { readFileSync } from 'node:fs';
import { createConnection } from 'node:net';
import { join } from 'node:path';

import { expect, test, type Page } from '@playwright/test';

import { EDGE_HTTPS_PORT } from './playwright.config';

/**
 * The retargeted origins, spelled WITHOUT a port.
 *
 * This is the whole reason the config maps the port in Chromium's resolver
 * rather than putting it in the URL: `REQUIRED_UPGRADE_ORIGIN` is
 * `https://embed.agent-harbor.test` exactly, and a port in the URL would be a
 * port in the `Origin` header.
 */
const RELAY_ORIGIN = 'https://embed.agent-harbor.test';
const CANONICAL_ORIGIN = 'https://agent-harbor.test';
const CALLBACK_ORIGIN = 'https://callback.agent-harbor.test';

/** The subprotocol `credential_location` admits, and only this one. */
const RELAY_SUBPROTOCOL = 'ah.tp.relay.v1';

/**
 * The client the lane registers in its embed directory.
 *
 * `tpwi-local-lane`'s `--embed-client` default, and WD8's own subject. It is
 * needed for the embed DOCUMENT (whose refusals are all 404, so a 200 has to
 * come from a registered client); the upgrade itself reads no registry.
 */
const EMBED_CLIENT = 'ide-codetracer';

/** The three loopback ports the lane binds, from its own declaration. */
const LANE_PORTS = { canonical: 19510, relay: 19511, callback: 19512 };

/** Whether something is listening on `127.0.0.1:port`. */
function listening(port: number): Promise<boolean> {
  return new Promise(resolve => {
    const socket = createConnection({ host: '127.0.0.1', port });
    const settle = (answer: boolean) => {
      socket.destroy();
      resolve(answer);
    };
    socket.setTimeout(2_000);
    socket.once('connect', () => settle(true));
    socket.once('timeout', () => settle(false));
    socket.once('error', () => settle(false));
  });
}

/**
 * What the page observed when it asked for one WebSocket.
 *
 * `code`/`reason` come from `onclose`. A browser deliberately does not expose
 * the handshake's HTTP status to script (it would be a cross-origin read
 * primitive), so a refusal is observed as "closed without opening" — which is
 * exactly the shape each control asserts.
 */
interface SocketOutcome {
  opened: boolean;
  subprotocol: string | null;
  errored: boolean;
  closed: boolean;
  code: number | null;
}

/**
 * Open one WebSocket from inside the page and report what happened.
 *
 * Driven in-page with `new WebSocket(...)` rather than through any Node client:
 * the row's subject is a *browser* handshake, and the `Origin`,
 * `Sec-WebSocket-Key` and `Sec-WebSocket-Version` headers a browser sends are
 * precisely the ones a Node client would be free to forge.
 */
async function openSocket(
  page: Page,
  url: string,
  subprotocol: string | undefined,
): Promise<SocketOutcome> {
  return page.evaluate(
    ([target, protocol]) =>
      new Promise<SocketOutcome>(resolve => {
        const outcome: SocketOutcome = {
          opened: false,
          subprotocol: null,
          errored: false,
          closed: false,
          code: null,
        };
        // The second argument is the ONE handshake header a page may choose,
        // and the contract requires exactly one value in it. `undefined` is
        // passed as a genuinely absent argument so the control arm sends no
        // `Sec-WebSocket-Protocol` header at all rather than an empty one.
        const socket = protocol === null ? new WebSocket(target) : new WebSocket(target, protocol);
        const done = () => resolve(outcome);
        const timer = setTimeout(done, 20_000);
        socket.onopen = () => {
          outcome.opened = true;
          outcome.subprotocol = socket.protocol;
          clearTimeout(timer);
          socket.close();
          done();
        };
        socket.onerror = () => {
          outcome.errored = true;
        };
        socket.onclose = event => {
          outcome.closed = true;
          outcome.code = event.code;
          if (!outcome.opened) {
            clearTimeout(timer);
            done();
          }
        };
      }),
    [url, subprotocol ?? null] as const,
  );
}

test('t_a_browser_completes_a_relay_upgrade_against_the_local_lane', async ({ page }, testInfo) => {
  // ------------------------------------------------------------------
  // PRECONDITIONS, which FAIL rather than skip
  // ------------------------------------------------------------------
  //
  // A skip reads as a pass in every summary this campaign has published, and
  // the row it would be reporting on is an end-to-end one whose whole value is
  // that it ran. So an absent edge or an absent lane is a failure naming the
  // command that fixes it.
  expect(
    await listening(EDGE_HTTPS_PORT),
    `the development TLS edge is not listening on 127.0.0.1:${EDGE_HTTPS_PORT}. Bring it up ` +
      'from the infra checkout, which is where nginx comes from:\n' +
      '  (cd ../../infra && REPRO_ENVIRONMENT=development repro up --activity edge)',
  ).toBe(true);
  for (const [name, port] of Object.entries(LANE_PORTS)) {
    expect(
      await listening(port),
      `the lane's ${name} ingress is not listening on 127.0.0.1:${port}. Bring the lane up with ` +
        'its committed recipe, which builds it with `--features dev-origin-retarget`:\n' +
        '  just start-tpwi-local-lane',
    ).toBe(true);
  }

  // THE TLS POSTURE, asserted from the RESOLVED LAUNCH CONFIGURATION rather
  // than from this suite's source text.
  //
  // The first two versions of this check grepped the config and the spec for
  // the two switches that would turn verification off, and both failed against
  // a suite that was doing exactly the right thing — the needles matched the
  // check's own source, and then the config's doc comment explaining why the
  // switches are absent. That is the same self-match that makes a
  // `pgrep -f "<pattern>"` loop never exit. Reading `testInfo.project.use` is
  // better than fixing the grep: it is what the browser was actually launched
  // with, so a switch added anywhere — config, CLI, a fixture override — is
  // caught, and prose about it never is.
  const use = testInfo.project.use as {
    ignoreHTTPSErrors?: boolean;
    launchOptions?: { args?: string[] };
  };
  expect(
    use.ignoreHTTPSErrors ?? false,
    'TLS verification is disabled through Playwright`s own option, which would delete the ' +
      'property this row is about: that a real browser trusts the org development root CA',
  ).toBe(false);
  const launchArgs = use.launchOptions?.args ?? [];
  // A floor first: an empty arg list would make the `some` below vacuous, and
  // this suite's config always passes several.
  expect(
    launchArgs.length,
    'control: no Chromium launch arguments were resolved, so the assertion below would pass ' +
      'against any configuration at all',
  ).toBeGreaterThan(3);
  expect(
    launchArgs.filter(arg => /ignore.*cert|allow-insecure|unsafely-treat/i.test(arg)),
    'a Chromium switch that weakens certificate handling is in the resolved launch arguments',
  ).toEqual([]);
  // And the resolver rule really is what maps the hostname, which is the other
  // half of the arrangement: it is what keeps the URL on the default port so
  // the `Origin` header carries none.
  expect(
    launchArgs.some(arg => arg.startsWith('--host-resolver-rules=')),
    'the resolver rule is absent, so the page could only be reached on an explicit port and ' +
      'the handshake`s Origin header would carry it',
  ).toBe(true);
  // And the anchor the chain is verified against really is the org development
  // root CA, read from the path `dev-edge.sh` pins as `KNOWN_CERT_ROOT`.
  const rootCa = readFileSync(join('/etc/mcl-dev-certs', 'root-ca.crt'), 'utf8');
  expect(
    rootCa.startsWith('-----BEGIN CERTIFICATE-----'),
    '/etc/mcl-dev-certs/root-ca.crt is not a PEM certificate',
  ).toBe(true);

  // ------------------------------------------------------------------
  // THE PAGE, served from the relay origin over the real TLS edge
  // ------------------------------------------------------------------
  //
  // The embed document is the one route the lane populates a fixture for, and
  // it is the page a relay client is really served from. Loading it — rather
  // than `about:blank` with an injected script — is what makes the document
  // origin the relay origin, and therefore what makes the `Origin` header on
  // the handshake below the browser's own doing rather than the test's.
  const response = await page.goto(`${RELAY_ORIGIN}/tp/${EMBED_CLIENT}/embed`);
  expect(response, 'the embed document produced a response').not.toBeNull();
  expect(
    response!.status(),
    'the embed document must be 200 for the registered client; 404 means the lane was built or ' +
      'started without its embed fixture, and `refusal_response` maps every embed refusal to 404',
  ).toBe(200);

  // The two facts the whole arrangement turns on, read from the page itself.
  expect(await page.evaluate(() => location.protocol), 'the page was served over TLS').toBe(
    'https:',
  );
  expect(
    await page.evaluate(() => location.origin),
    "the document origin must be the relay origin WITHOUT a port, or the handshake's `Origin` " +
      'header cannot byte-equal REQUIRED_UPGRADE_ORIGIN',
  ).toBe(RELAY_ORIGIN);

  // ------------------------------------------------------------------
  // THE DELIVERABLE: the browser completes the upgrade
  // ------------------------------------------------------------------
  const upgraded = await openSocket(
    page,
    `wss://embed.agent-harbor.test/tp/${EMBED_CLIENT}/relay`,
    RELAY_SUBPROTOCOL,
  );
  expect(
    upgraded.opened,
    'the browser did not complete the relay upgrade. Every refusal in `decide_upgrade` answers ' +
      '403 and a browser cannot read the status, so check the lane`s log for the refusal label: ' +
      '`origin` means the Origin header carried a port (the resolver rule must map the port, not ' +
      'the URL), `subprotocol` means the offered list was not exactly one marker, and ' +
      '`no_connect_info` means the ingress served without ' +
      'into_make_service_with_connect_info::<SocketAddr>(). ' +
      `Observed: ${JSON.stringify(upgraded)}`,
  ).toBe(true);
  // RFC 6455 §4.2.2: the server echoes the one subprotocol it agreed. Without
  // this the handshake could succeed while the negotiation failed, and a
  // conforming client would close the socket it had just opened — which is a
  // pass that means the opposite of what it looks like.
  expect(
    upgraded.subprotocol,
    'the server must echo the agreed subprotocol, which is what `protocols([RELAY_SUBPROTOCOL])` ' +
      'in the handler is for',
  ).toBe(RELAY_SUBPROTOCOL);

  // ------------------------------------------------------------------
  // THE GRANT-VALIDATION SURFACE, observed and NOT claimed
  // ------------------------------------------------------------------
  //
  // The verification row this file is named for also asks for *"a grant
  // validation against the locally-served surfaces"*. That clause is NOT
  // satisfied here and cannot be against the committed lane: `grant_validate`
  // is handed `BTreeMap::new()` and an empty `EmbedKeyDirectory`
  // (`tpwi-local-lane.rs`'s `relay_surfaces`), so every request takes the
  // admission-refusal path. D5 says so — *"Every store starts empty … The ONE
  // exception is the embed document's client directory"* — and names populating
  // the rest as **D6's**, which M30 explicitly does not implement.
  //
  // So what is asserted is the weaker, true thing: the surface is REACHABLE
  // from a real browser over the edge, and it refuses rather than 404s. A
  // successful validation needs a minted grant, and that is WD8's.
  const validate = await page.evaluate(async client => {
    const response = await fetch(`/tp/${client}/grant/validate`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: '{}',
    });
    return response.status;
  }, EMBED_CLIENT);
  expect(
    [404, 405].includes(validate),
    `the grant-validation surface answered ${validate} to a browser on the relay origin; 404 ` +
      'means it is not mounted and 405 means it is mounted without POST, and either would ' +
      'contradict D2b`s composition',
  ).toBe(false);
  testInfo.annotations.push({
    type: 'grant-validate-reachable',
    description:
      `POST /tp/${EMBED_CLIENT}/grant/validate answered ${validate} from the browser. This is ` +
      'the row`s "grant validation" clause REACHED, not SATISFIED: the lane`s grant store is ' +
      'empty by design and a successful validation needs D6/WD8`s fixture.',
  });

  // ------------------------------------------------------------------
  // C1. A path the relay router does not mount
  // ------------------------------------------------------------------
  const wrongPath = await openSocket(
    page,
    `wss://embed.agent-harbor.test/tp/${EMBED_CLIENT}/not-the-relay`,
    RELAY_SUBPROTOCOL,
  );
  expect(
    wrongPath.opened,
    'control C1: a path the relay router does not mount completed an upgrade, so the passing arm ' +
      'above is not attributable to the relay route',
  ).toBe(false);

  // ------------------------------------------------------------------
  // C2. The same URL, with no subprotocol offered
  // ------------------------------------------------------------------
  //
  // The sharpest control in the file: identical hostname, identical TLS,
  // identical route, and the handshake must still be refused — by
  // `credential_location`, which admits only a one-element list equal to the
  // marker and refuses an EMPTY list for the same reason. Anything that opened
  // this socket would be opening sockets without the contract's admission
  // decision having run.
  const noSubprotocol = await openSocket(
    page,
    `wss://embed.agent-harbor.test/tp/${EMBED_CLIENT}/relay`,
    undefined,
  );
  expect(
    noSubprotocol.opened,
    'control C2: the relay upgrade completed with NO subprotocol offered. `credential_location` ' +
      'requires exactly `[' +
      RELAY_SUBPROTOCOL +
      ']`, so something other than the contract`s admission decision opened this socket — a ' +
      'permissive proxy, or a handler that never consulted it',
  ).toBe(false);

  // ------------------------------------------------------------------
  // C3 / C4. An origin that does not serve the upgrade
  // ------------------------------------------------------------------
  //
  // The handshake is attempted from the SAME page, at the same relay path, on
  // the other two declared hostnames. Everything the contract checks is then
  // held constant — the `Origin` header is still the relay origin, the
  // subprotocol is still the marker, the TLS is still the same leaf — and the
  // only thing that differs is which of the lane's three ingresses the edge
  // hands the request to. So a failure here is attributable to the INGRESS not
  // serving the row, which is the property the row asks about.
  //
  // Two origins rather than one: the callback origin exists so that a document
  // carrying a completion nonce is same-origin with nothing that holds a
  // session, and "nothing" has to include the relay.
  //
  // An earlier draft NAVIGATED to each origin first. That was worse in two
  // ways and failed for a third: it changed two variables at once (the ingress
  // AND the `Origin` header, so a refusal could not be attributed), and the
  // canonical ingress answers `/` with an empty 404, for which Chromium
  // substitutes its own error page — whose `location.origin` is the string
  // `"null"`, an opaque origin, so the arm's own precondition failed.
  for (const [arm, name, origin] of [
    [3, 'canonical', CANONICAL_ORIGIN],
    [4, 'callback', CALLBACK_ORIGIN],
  ] as const) {
    const host = new URL(origin).host;
    const elsewhere = await openSocket(
      page,
      `wss://${host}/tp/${EMBED_CLIENT}/relay`,
      RELAY_SUBPROTOCOL,
    );
    expect(
      elsewhere.opened,
      `control C${arm}: the ${name} ingress completed a relay upgrade at ` +
        `wss://${host}/tp/${EMBED_CLIENT}/relay. Only the relay entry point composes ` +
        '`relay_router_with_socket`, so if this one opens too, the passing arm above is not ' +
        `attributable to the relay origin. Observed: ${JSON.stringify(elsewhere)}`,
    ).toBe(false);
  }
});
