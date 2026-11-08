/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * TPWI **M29 unit C3** — `t_the_embed_sdk_agrees_with_upstreams_own_manifest_vectors`.
 *
 * The plan's row (`platform/specs/Third-Party-Web-Integration.part7-M29.milestones.org`,
 * `***** C3 — the embed SDK on our own origin`):
 *
 * > `@agent-harbor/embed` and `@agent-harbor/embed-protocol` loaded in a page
 * > served from `ide.codetracer.test`, with the manifest parser asserted
 * > against upstream's own differential vectors
 * > (`js-libs/embed-protocol/src/generated/manifest-vectors.ts`) rather than
 * > against our reading of the grammar.
 *
 * # What this adds over `t_tool_manifest_parser_differential`, and why it is a
 * # different test rather than another `it` in that file
 *
 * That test already runs every generated vector through `../src/manifest.ts`.
 * It runs them in **Node under vitest**, against the **TypeScript sources**, on
 * no origin at all. Three things are therefore outside its reach, and all three
 * are what C3 is for:
 *
 * 1. **The shipped bytes.** This test loads `dist/`, over HTTP, into a real
 *    Chromium — the artifact a site pins and self-hosts. A `dist/` built from
 *    stale sources, or an emit that drops a module, is invisible to a test that
 *    imports `../src/`. {@link assertTheShippedArtifactsAreNotStale} refuses a
 *    `dist/` older than its own `src/`.
 * 2. **The origin.** `tool_manifest_hash` is a *browser*-side obligation: the
 *    site's page computes it over the canonical bytes. `crypto.subtle` exists
 *    only in a **secure context**, so the hash half of the contract is
 *    unreachable from `file://` or from `http://` on a non-loopback name. The
 *    Node differential says so in its own words — the canonical bytes are *"the
 *    half of the hash contract this side can carry"*. Here the page computes
 *    SHA-256 itself and the digest is compared to the vector's `hash`, which the
 *    **Rust** parser measured. That closes the other half, and it closes it only
 *    because the page is on a real HTTPS origin.
 * 3. **`@agent-harbor/embed`.** The site-facing SDK reaches the parser through
 *    `initSiteEnforcement` -> `readConsentedManifest`. This test drives that
 *    path in the page, from the shipped `dist/` of both packages, resolved
 *    through an import map exactly as a self-hosting site's bundler would.
 *
 * # The expectations never reach the page
 *
 * The page is handed `{ id, input }` and nothing else. It returns the outcome
 * the shipped parser reached; this file compares it to
 * `src/generated/manifest-vectors.ts`. `manifest-vectors` is **not** reachable
 * from `dist/index.js`'s export graph (it is not re-exported by `index.ts`), and
 * {@link servedPaths} is asserted to contain no request for it — so "the page
 * was handed the answers" is not merely unintended, it is measured not to have
 * happened.
 *
 * # No mock, no stub, no fake
 *
 * The repository's mock-justification rule applies to this header, and the
 * honest entry is: **there is nothing to justify.** Real Chromium, real TLS with
 * the real installed certificate, the real shipped bundles, the real generated
 * vectors. The one piece of scaffolding is the HTTPS **origin** — a Node
 * `https` server rather than `infra/services/nginx/dev-edge.sh` — and it is not
 * a stub of anything: it reads the same leaf from the same location
 * `dev-edge.sh` reads, serves the same bytes a site would self-host, and
 * carries no CA of its own. nginx is absent from this repository's dev shell,
 * so `dev-edge.sh` is not runnable here; what C3 needs from it is a TLS origin
 * for that hostname, which is what this provides.
 *
 * # The certificate: read `/etc/mcl-dev-certs`, or fail loudly
 *
 * `metacraft-dev-guidelines/policies/environment-domains-and-dev-certificates.md`
 * §5 requires a dev environment to read that location "or fail loudly. It must
 * not carry its own copy, generate its own CA, or accept a path from the
 * environment." So {@link DEV_CERT_ROOT} and {@link LEAF_DIR} are literals: no
 * environment variable can redirect them, nothing here mints anything, and a
 * missing or unreadable leaf **fails** with the path named. It never skips.
 *
 * # What proves the chain, and what the browser cannot be told
 *
 * Two clients, because they can be told different things:
 *
 * * **Node** accepts an explicit trust anchor, so the `tls` leg passes
 *   `root-ca.crt` as the *only* `ca` and requires `authorized`. Its control
 *   repeats the handshake with an empty `ca` set and requires
 *   `SELF_SIGNED_CERT_IN_CHAIN` — without that, "verified" would be a statement
 *   about this machine's trust store rather than about the chain.
 * * **Chromium has no such API.** Its trust anchor is necessarily the host's,
 *   which is why the browser leg does not assert the chain. It asserts the two
 *   things it *can*: the peer certificate is byte-for-byte the installed leaf
 *   (`securityDetails()` compared to the parsed file — issuer, subject and both
 *   validity bounds), and the browser is really validating, since the same
 *   browser refuses `a.b.codetracer.test` — two labels under a one-label
 *   wildcard — with `ERR_CERT_COMMON_NAME_INVALID`. A browser that ignored
 *   certificate errors would load that too.
 *
 * Neither leg uses `ignoreHTTPSErrors`, and neither passes
 * `--ignore-certificate-errors`.
 *
 * # Resolution is per connection, and that is the design
 *
 * No `.test` name resolves on this host, deliberately: the M29 plan's A2 records
 * that "no resolution change is wanted in `infra`" and that these lanes "map
 * hostnames per-connection". Chromium gets `--host-resolver-rules`; the Node
 * client connects to the loopback socket and passes `servername`.
 *
 * # `playwright`
 *
 * Resolved from the workspace root's pinned `playwright@1.59.1` — the same
 * single pin `webui/e2e-tests` drives, and the version the dev shell's
 * `PLAYWRIGHT_BROWSERS_PATH` supplies a Chromium for. It is deliberately **not**
 * added to this package's `devDependencies`: that would need a `yarn.lock`
 * entry, and this package ships `dist` and `src` only, so the dependency would
 * be a lockfile change in service of a file that is never published. The file is
 * excluded from the package's default `vitest run` for the same reason C1 and
 * C2 have their own recipes: it needs a browser and an installed certificate,
 * and `just js-libs-embed-check` must stay runnable without either. Run it with
 * `just test-tpwi-m29-c3`.
 */

import { X509Certificate } from 'node:crypto';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { createServer, type Server } from 'node:https';
import { createConnection } from 'node:net';
import type { AddressInfo } from 'node:net';
import { dirname, join, resolve, sep } from 'node:path';
import { connect, type TLSSocket } from 'node:tls';
import { fileURLToPath } from 'node:url';

import { chromium, type Browser, type Page } from 'playwright';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

import { MANIFEST_VECTORS } from '../src/generated/manifest-vectors.js';

// ---------------------------------------------------------------------------
// The installed dev certificate. Literals, per policy §5.
// ---------------------------------------------------------------------------

/** The one location a dev environment may read certificates from. */
const DEV_CERT_ROOT = '/etc/mcl-dev-certs';

/** The development root CA every leaf under {@link DEV_CERT_ROOT} chains to. */
const ROOT_CA_PATH = `${DEV_CERT_ROOT}/root-ca.crt`;

/** The `codetracer.test` leaf's directory. `ide.codetracer.test` is under its wildcard. */
const LEAF_DIR = `${DEV_CERT_ROOT}/codetracer.test`;

/** The origin C3 names. */
const ORIGIN_HOST = 'ide.codetracer.test';

/**
 * A host the installed leaf must NOT cover: `*.codetracer.test` is one label.
 *
 * The browser's "is it really validating" control navigates here.
 */
const TWO_LABEL_HOST = 'a.b.codetracer.test';

/**
 * The number of vectors `src/generated/manifest-vectors.ts` carries.
 *
 * Pinned as a literal **and** re-derived from the file's own text
 * ({@link countVectorsInGeneratedSource}), because the failure this guards is a
 * vector list that became empty or truncated: `for (const v of [])` agrees with
 * everything. A regeneration that legitimately adds vectors fails here and the
 * number is updated deliberately.
 */
const EXPECTED_VECTOR_COUNT = 48;

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

const HERE = dirname(fileURLToPath(import.meta.url));
const PROTOCOL_PACKAGE = resolve(HERE, '..');
const EMBED_PACKAGE = resolve(HERE, '../../embed');

/** Where each package's shipped bundle is served from, keyed by URL prefix. */
const SERVED_PACKAGES: ReadonlyArray<{ prefix: string; dist: string; name: string }> = [
  {
    prefix: '/embed-protocol/',
    dist: join(PROTOCOL_PACKAGE, 'dist'),
    name: '@agent-harbor/embed-protocol',
  },
  { prefix: '/embed/', dist: join(EMBED_PACKAGE, 'dist'), name: '@agent-harbor/embed' },
];

/**
 * Modules that must be fetched from the origin for the page to be running the
 * shipped code rather than something it inlined.
 *
 * `manifest.js` is the parser itself; `manifest-agreement.js` and `init.js` are
 * the `@agent-harbor/embed` path into it.
 */
const MODULES_THE_PAGE_MUST_FETCH: readonly string[] = [
  '/embed-protocol/index.js',
  '/embed-protocol/manifest.js',
  '/embed-protocol/manifest-agreement.js',
  '/embed/index.js',
  '/embed/init.js',
  '/embed/enforcement.js',
];

/**
 * The generated vectors, which the page must never fetch.
 *
 * `index.ts` does not re-export them, so this is a measurement of that fact
 * rather than a hope about it.
 */
const THE_ANSWERS = '/embed-protocol/generated/manifest-vectors.js';

// ---------------------------------------------------------------------------
// Outcomes and the comparison, shared by the measurement and by its control
// ---------------------------------------------------------------------------

/** What the page reports for one input. */
type PageOutcome =
  | {
      readonly id: string;
      readonly outcome: 'accepted';
      readonly canonical: string;
      readonly hash: string;
    }
  | {
      readonly id: string;
      readonly outcome: 'rejected';
      readonly refusalClass: string;
      readonly detail: string;
    };

/** Every way the page's outcome can part from the generated one. */
type DisagreementReason =
  | 'expected_accepted_but_refused'
  | 'expected_refusal_but_accepted'
  | 'canonical_differs'
  | 'hash_differs'
  | 'refusal_class_differs'
  | 'the_page_did_not_answer'
  | 'the_page_answered_about_an_unknown_vector';

/** One parting, named. */
interface Disagreement {
  readonly id: string;
  readonly reason: DisagreementReason;
  readonly expected: string;
  readonly observed: string;
}

/**
 * Compare what the page reached to what the Rust parser measured.
 *
 * The **whole** outcome, not a pass/fail bit: for an accepted manifest both the
 * canonical bytes and the SHA-256 over them, for a refusal the refusal class. A
 * comparison of "did it refuse" would be satisfied by a parser that refuses for
 * the wrong reason, which is exactly how two implementations drift apart while
 * both look correct.
 *
 * Shared with the tampering control below, so the green this function reports
 * for the real run is a green from a function that has been shown, in the same
 * run, to report each of its failure reasons.
 */
function disagreements(
  expected: readonly (typeof MANIFEST_VECTORS)[number][],
  observed: readonly PageOutcome[],
): Disagreement[] {
  const found: Disagreement[] = [];
  const byId = new Map(observed.map(outcome => [outcome.id, outcome]));
  const expectedIds = new Set(expected.map(vector => vector.id));

  for (const outcome of observed) {
    if (!expectedIds.has(outcome.id)) {
      found.push({
        id: outcome.id,
        reason: 'the_page_answered_about_an_unknown_vector',
        expected: '(no such vector)',
        observed: outcome.outcome,
      });
    }
  }

  for (const vector of expected) {
    const outcome = byId.get(vector.id);
    if (outcome === undefined) {
      found.push({
        id: vector.id,
        reason: 'the_page_did_not_answer',
        expected: vector.outcome,
        observed: '(nothing)',
      });
      continue;
    }
    if (vector.outcome === 'accepted') {
      if (outcome.outcome !== 'accepted') {
        found.push({
          id: vector.id,
          reason: 'expected_accepted_but_refused',
          expected: 'accepted',
          observed: `${outcome.refusalClass}: ${outcome.detail}`,
        });
        continue;
      }
      if (outcome.canonical !== vector.canonical) {
        found.push({
          id: vector.id,
          reason: 'canonical_differs',
          expected: vector.canonical,
          observed: outcome.canonical,
        });
      }
      if (outcome.hash !== vector.hash) {
        found.push({
          id: vector.id,
          reason: 'hash_differs',
          expected: vector.hash,
          observed: outcome.hash,
        });
      }
      continue;
    }
    if (outcome.outcome !== 'rejected') {
      found.push({
        id: vector.id,
        reason: 'expected_refusal_but_accepted',
        expected: `refused (${vector.class})`,
        observed: outcome.canonical,
      });
      continue;
    }
    if (outcome.refusalClass !== vector.class) {
      found.push({
        id: vector.id,
        reason: 'refusal_class_differs',
        expected: vector.class,
        observed: `${outcome.refusalClass}: ${outcome.detail}`,
      });
    }
  }
  return found;
}

// ---------------------------------------------------------------------------
// Preconditions. Every one of these FAILS; none of them skips.
// ---------------------------------------------------------------------------

/** Read a file that must exist, or throw naming it and what installs it. */
function readOrRefuse(path: string, what: string): Buffer {
  try {
    return readFileSync(path);
  } catch (error) {
    throw new Error(
      `TPWI M29 C3 cannot run: ${what} is missing or unreadable at ${path}. ` +
        `This row needs the dev certificate for ${LEAF_DIR} MINTED AND INSTALLED ` +
        `(M29 unit A2, infra's 'just mint-dev-certs' plus a rebuild that carries ` +
        `mcl.devCertificates.domains). It is NOT skippable: a skipped origin test ` +
        `is indistinguishable from a passing one. Underlying error: ${String(error)}`,
    );
  }
}

/** Every `.ts` under `src/`, relative to it, with its mtime. */
function sourceFiles(root: string, relative = ''): Array<{ relative: string; mtimeMs: number }> {
  const out: Array<{ relative: string; mtimeMs: number }> = [];
  for (const entry of readdirSync(join(root, relative), { withFileTypes: true })) {
    const next = relative === '' ? entry.name : `${relative}/${entry.name}`;
    if (entry.isDirectory()) {
      out.push(...sourceFiles(root, next));
    } else if (entry.name.endsWith('.ts') && !entry.name.endsWith('.d.ts')) {
      out.push({ relative: next, mtimeMs: statSync(join(root, next)).mtimeMs });
    }
  }
  return out;
}

/**
 * Refuse a `dist/` that does not cover, or is older than, its `src/`.
 *
 * Without this the row's subject — *the shipped parser* — could be last month's
 * emit while `src/` carries the fix under test, and the test would pass about
 * the wrong bytes. A missing output and a stale output are both failures, and
 * both name the build command.
 */
function assertTheShippedArtifactsAreNotStale(packageDir: string, name: string): void {
  const src = join(packageDir, 'src');
  const dist = join(packageDir, 'dist');
  const stale: string[] = [];
  for (const file of sourceFiles(src)) {
    const emitted = join(dist, file.relative.replace(/\.ts$/, '.js'));
    let emittedMtime: number;
    try {
      emittedMtime = statSync(emitted).mtimeMs;
    } catch {
      stale.push(`${file.relative} -> ${emitted} (absent)`);
      continue;
    }
    if (emittedMtime < file.mtimeMs) {
      stale.push(`${file.relative} is newer than ${emitted}`);
    }
  }
  if (stale.length > 0) {
    throw new Error(
      `TPWI M29 C3 cannot run: ${name}'s dist/ is stale or incomplete, so the ` +
        `"shipped" parser this row loads would not be the current one. Run ` +
        `\`yarn workspace ${name} run build\` (or \`just test-tpwi-m29-c3\`, which ` +
        `builds both packages first). Stale: ${stale.join('; ')}`,
    );
  }
}

/** Count `id:` members in the generated vector source, from its own text. */
function countVectorsInGeneratedSource(): number {
  const text = readFileSync(join(PROTOCOL_PACKAGE, 'src/generated/manifest-vectors.ts'), 'utf8');
  const after = text.slice(text.indexOf('export const MANIFEST_VECTORS'));
  return after.split('\n').filter(line => /^\s{4}id: '/.test(line)).length;
}

// ---------------------------------------------------------------------------
// The page
// ---------------------------------------------------------------------------

/**
 * The harness's own page.
 *
 * It holds no copy of the grammar and no expectation. It imports the two
 * shipped bundles through an import map — the resolution a self-hosting site's
 * bundler performs for `@agent-harbor/embed`'s bare
 * `from '@agent-harbor/embed-protocol'` — and exposes two thin entry points.
 */
const PAGE_HTML = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>TPWI M29 C3</title>
<script type="importmap">
{"imports":{
  "@agent-harbor/embed-protocol":"/embed-protocol/index.js",
  "@agent-harbor/embed":"/embed/index.js"
}}
</script>
<script type="module">
import { parseToolManifest, isRefusal } from '@agent-harbor/embed-protocol';
import { initSiteEnforcement } from '@agent-harbor/embed';

// SHA-256 over the canonical bytes, computed HERE. \`crypto.subtle\` exists only
// in a secure context, so this is the clause the origin pays for.
async function sha256Hex(text) {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
  return Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2, '0')).join('');
}

window.__c3 = {
  // The page receives { id, input } and returns the outcome. It is never told
  // what the outcome should be.
  async runVectors(inputs) {
    const out = [];
    for (const { id, input } of inputs) {
      const parsed = parseToolManifest(input);
      if (isRefusal(parsed)) {
        out.push({ id, outcome: 'rejected', refusalClass: parsed.refusalClass, detail: parsed.detail });
      } else {
        out.push({ id, outcome: 'accepted', canonical: parsed.canonicalJson, hash: await sha256Hex(parsed.canonicalJson) });
      }
    }
    return out;
  },
  // \`@agent-harbor/embed\`'s production entry point, on this origin.
  initSiteEnforcement(manifest, consentedManifestDocument) {
    const result = initSiteEnforcement({ manifest, consentedManifestDocument });
    if (result.ok) {
      return {
        ok: true,
        consentedCanonicalJson: result.initialized.consented.canonicalJson,
        consentedTools: result.initialized.consented.tools.map(t => ({
          name: t.name,
          parameters: t.parameters.map(p => ({ name: p.name, type: p.type, required: p.required })),
        })),
      };
    }
    return { ok: false, refusal: result.refusal };
  },
  environment() {
    return {
      origin: location.origin,
      protocol: location.protocol,
      hostname: location.hostname,
      isSecureContext: window.isSecureContext,
      hasSubtleCrypto: typeof crypto.subtle?.digest === 'function',
    };
  },
};
window.__c3Ready = true;
</script>
</head>
<body><p>TPWI M29 C3</p></body>
</html>
`;

/** What the page's `initSiteEnforcement` wrapper returns. */
type InitOutcome =
  | {
      readonly ok: true;
      readonly consentedCanonicalJson: string;
      readonly consentedTools: ReadonlyArray<{
        readonly name: string;
        readonly parameters: ReadonlyArray<{
          readonly name: string;
          readonly type: string;
          readonly required: boolean;
        }>;
      }>;
    }
  | { readonly ok: false; readonly refusal: { readonly kind: string; readonly defects?: unknown } };

/** What `__c3.environment()` reports. */
interface PageEnvironment {
  readonly origin: string;
  readonly protocol: string;
  readonly hostname: string;
  readonly isSecureContext: boolean;
  readonly hasSubtleCrypto: boolean;
}

/** The handle the page exposes, as this file sees it through `evaluate`. */
interface C3Window {
  __c3: {
    runVectors(inputs: ReadonlyArray<{ id: string; input: string }>): Promise<PageOutcome[]>;
    initSiteEnforcement(manifest: unknown, consentedManifestDocument: string): InitOutcome;
    environment(): PageEnvironment;
  };
}

// ---------------------------------------------------------------------------
// Suite state
// ---------------------------------------------------------------------------

let server: Server | undefined;
let browser: Browser | undefined;
let page: Page | undefined;
let port = 0;
let installedLeaf: X509Certificate | undefined;
let installedRoot: X509Certificate | undefined;
/**
 * The TLS details of the ONE navigation that loaded the page under test.
 *
 * Captured in `beforeAll` and asserted below rather than re-fetched: a second
 * `goto` on the page that holds `window.__c3` would tear down the module graph
 * the later arms measure, and the control that follows navigates a page of its
 * own for the same reason.
 */
let originSecurity:
  | { issuer: string; subjectName: string; validFrom: number; validTo: number }
  | undefined;
/** Every path the origin served, in order. The page's own module graph. */
const servedPaths: string[] = [];
const pageErrors: string[] = [];

function originUrl(host = ORIGIN_HOST): string {
  return `https://${host}:${port}/`;
}

function requireBrowser(): Browser {
  if (browser === undefined) {
    throw new Error('the browser was never launched; beforeAll must have failed');
  }
  return browser;
}

function requirePage(): Page {
  if (page === undefined) {
    throw new Error('the page was never opened; beforeAll must have failed');
  }
  return page;
}

/** One TLS handshake against the origin, with an explicit `ca` set. */
async function handshake(
  ca: readonly Buffer[],
  servername: string,
): Promise<{ authorized: boolean; error?: string }> {
  return new Promise(resolvePromise => {
    // The socket is opened to the loopback address and the name is carried in
    // SNI, which is the per-connection mapping A2 records for this lane.
    const socket: TLSSocket = connect({
      socket: createConnection({ host: '127.0.0.1', port }),
      servername,
      ca: [...ca],
    });
    socket.once('secureConnect', () => {
      const authorized = socket.authorized;
      const error = socket.authorizationError;
      socket.destroy();
      resolvePromise(
        error === null || error === undefined
          ? { authorized }
          : { authorized, error: String((error as NodeJS.ErrnoException).code ?? error) },
      );
    });
    socket.once('error', (error: NodeJS.ErrnoException) => {
      socket.destroy();
      resolvePromise({ authorized: false, error: String(error.code ?? error.message) });
    });
  });
}

beforeAll(async () => {
  // 1. The certificate, from the one permitted location.
  const certPem = readOrRefuse(`${LEAF_DIR}/fullchain.pem`, 'the codetracer.test leaf chain');
  const keyPem = readOrRefuse(`${LEAF_DIR}/key.pem`, "the codetracer.test leaf's private key");
  const rootPem = readOrRefuse(ROOT_CA_PATH, 'the Metacraft Labs development root CA');
  installedLeaf = new X509Certificate(certPem);
  installedRoot = new X509Certificate(rootPem);

  // 2. The shipped artifacts, and that they are the current ones.
  assertTheShippedArtifactsAreNotStale(PROTOCOL_PACKAGE, '@agent-harbor/embed-protocol');
  assertTheShippedArtifactsAreNotStale(EMBED_PACKAGE, '@agent-harbor/embed');

  // 3. The origin. One cert, one key, read above; nothing generated.
  server = createServer({ cert: certPem, key: keyPem }, (request, response) => {
    const path = (request.url ?? '/').split('?')[0] ?? '/';
    servedPaths.push(path);
    if (path === '/' || path === '/index.html') {
      response.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
      response.end(PAGE_HTML);
      return;
    }
    const served = SERVED_PACKAGES.find(candidate => path.startsWith(candidate.prefix));
    if (served !== undefined && path.endsWith('.js')) {
      const relative = path.slice(served.prefix.length);
      const file = resolve(served.dist, relative);
      // Containment, checked on the resolved path: a request is a URL from a
      // browser, and `../` in one must not reach outside the bundle.
      if (file === served.dist || file.startsWith(served.dist + sep)) {
        try {
          const body = readFileSync(file);
          response.writeHead(200, {
            'content-type': 'text/javascript; charset=utf-8',
            'content-length': String(body.byteLength),
          });
          response.end(body);
          return;
        } catch {
          /* fall through to 404 */
        }
      }
    }
    response.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' });
    response.end('not found');
  });
  await new Promise<void>(done => server?.listen(0, '127.0.0.1', done));
  port = (server.address() as AddressInfo).port;

  // 4. The browser. No `ignoreHTTPSErrors`, no `--ignore-certificate-errors`:
  //    the handshake below is a real validation. The dev shell exports an HTTPS
  //    proxy, which would answer a loopback origin with 502, so the browser's
  //    environment is handed to it with every proxy variable removed.
  const browserEnv: Record<string, string> = {};
  for (const [name, value] of Object.entries(process.env)) {
    if (value !== undefined && !/proxy/i.test(name)) browserEnv[name] = value;
  }
  browserEnv['no_proxy'] = '*';
  browserEnv['NO_PROXY'] = '*';
  browser = await chromium.launch({
    env: browserEnv,
    args: [
      '--no-proxy-server',
      `--host-resolver-rules=MAP ${ORIGIN_HOST} 127.0.0.1,MAP ${TWO_LABEL_HOST} 127.0.0.1`,
    ],
  });
  page = await browser.newPage();
  page.on('pageerror', error => pageErrors.push(error.message));
  page.on('console', message => {
    if (message.type() === 'error') pageErrors.push(`console: ${message.text()}`);
  });

  const response = await requirePage().goto(originUrl(), { waitUntil: 'load', timeout: 30_000 });
  if (response === null) {
    throw new Error(`TPWI M29 C3: no response from ${originUrl()}`);
  }
  const security = await response.securityDetails();
  if (security === null) {
    throw new Error(
      `TPWI M29 C3: ${originUrl()} reported no TLS security details, so the page ` +
        `was not served over TLS. The origin clause of this row is not satisfied.`,
    );
  }
  originSecurity = {
    issuer: security.issuer ?? '',
    subjectName: security.subjectName ?? '',
    validFrom: security.validFrom ?? 0,
    validTo: security.validTo ?? 0,
  };

  await requirePage().waitForFunction('window.__c3Ready === true', undefined, { timeout: 30_000 });
}, 180_000);

afterAll(async () => {
  await browser?.close();
  await new Promise<void>(done => {
    if (server === undefined) {
      done();
      return;
    }
    server.close(() => done());
  });
});

describe('t_the_embed_sdk_agrees_with_upstreams_own_manifest_vectors', () => {
  it('runs in a page served from https://ide.codetracer.test, over the installed certificate', async () => {
    expect(pageErrors, 'the page loaded both shipped bundles without error').toEqual([]);

    const environment = await requirePage().evaluate(() =>
      (window as unknown as C3Window).__c3.environment(),
    );

    // The origin itself, read from inside the page. `localhost` or `file://`
    // cannot satisfy this, which is the whole point of the row.
    expect(environment.origin).toBe(`https://${ORIGIN_HOST}:${port}`);
    expect(environment.protocol).toBe('https:');
    expect(environment.hostname).toBe(ORIGIN_HOST);
    // And the consequence the measurement depends on: SubtleCrypto is a
    // secure-context API, so the in-page SHA-256 below is only reachable here.
    expect(environment.isSecureContext).toBe(true);
    expect(environment.hasSubtleCrypto).toBe(true);

    // The page is running the SHIPPED bundles, fetched from this origin.
    for (const module of MODULES_THE_PAGE_MUST_FETCH) {
      expect(servedPaths, `the page fetched ${module} from the origin`).toContain(module);
    }
    // And it was never handed the answers.
    expect(servedPaths, 'the page never fetched the generated vectors').not.toContain(THE_ANSWERS);
  });

  it('the peer certificate is the installed leaf, and the browser is really validating it', async () => {
    const leaf = installedLeaf;
    const root = installedRoot;
    const security = originSecurity;
    if (leaf === undefined) throw new Error('the installed leaf was not parsed');
    if (root === undefined) throw new Error('the installed root CA was not parsed');
    if (security === undefined) throw new Error('the origin navigation reported no TLS details');

    // The installed leaf is issued by the installed root — both read from
    // `/etc/mcl-dev-certs`, so the issuer the browser reports below is tied to
    // a file on disk rather than to a string this test chose.
    expect(leaf.issuer).toBe(root.subject);

    // Compared field by field against the PARSED FILE, so this cannot pass for
    // some other certificate that happens to name the same host. Both validity
    // bounds are included: subject and issuer alone would also match a
    // re-issued leaf, and this row's subject is the leaf that is installed now.
    expect(security.subjectName).toBe(leaf.subject.replace(/^CN=/, ''));
    expect(security.issuer).toBe(root.subject.replace(/^CN=/, ''));
    expect(security.validFrom).toBe(Math.floor(new Date(leaf.validFrom).getTime() / 1000));
    expect(security.validTo).toBe(Math.floor(new Date(leaf.validTo).getTime() / 1000));
    expect(leaf.subjectAltName).toContain('DNS:*.codetracer.test');
    expect(leaf.subjectAltName).not.toContain(`DNS:${TWO_LABEL_HOST}`);

    // THE CONTROL for everything above. `*.codetracer.test` is ONE label, so a
    // browser that validates names refuses `a.b.codetracer.test` — the same
    // socket, the same certificate, the same browser. Without this arm, a
    // Chromium that ignored certificate errors would produce every green above.
    //
    // It runs on a page of its own. A refused navigation leaves Chromium
    // committing `chrome-error://chromewebdata/`, which interrupts the next
    // `goto` on that page ("Navigation to … is interrupted by another
    // navigation", measured here), and the page under test must keep the module
    // graph the later arms measure.
    const scratch = await requireBrowser().newPage();
    try {
      const refusal = await scratch
        .goto(originUrl(TWO_LABEL_HOST), { waitUntil: 'load', timeout: 30_000 })
        .then(() => 'NAVIGATED')
        .catch((error: Error) => error.message);
      expect(
        refusal,
        'the browser must refuse a host outside the installed leaf’s one wildcard label',
      ).toContain('ERR_CERT_COMMON_NAME_INVALID');
    } finally {
      await scratch.close();
    }
  });

  it('the chain verifies against the explicitly supplied development root, and not otherwise', async () => {
    const rootPem = readFileSync(ROOT_CA_PATH);

    // `ca` is the installed root and NOTHING else, so a pass here is a
    // statement about the chain rather than about this machine's trust store.
    const verified = await handshake([rootPem], ORIGIN_HOST);
    expect(verified.error, `handshake against ${ROOT_CA_PATH} failed`).toBeUndefined();
    expect(verified.authorized).toBe(true);

    // THE CONTROL: the same handshake with no trust anchor at all must fail.
    // Without it, `authorized === true` above could be ambient.
    const unanchored = await handshake([], ORIGIN_HOST);
    expect(unanchored.authorized).toBe(false);
    expect(unanchored.error).toBe('SELF_SIGNED_CERT_IN_CHAIN');

    // And the name scope, proved a second time by a client that was handed the
    // root explicitly: two labels under a one-label wildcard is refused.
    const twoLabel = await handshake([rootPem], TWO_LABEL_HOST);
    expect(twoLabel.authorized).toBe(false);
    expect(twoLabel.error).toBe('ERR_TLS_CERT_ALTNAME_INVALID');
  });

  it('the generated vector list is the one this row claims to cover', () => {
    // Three independent readings of one number: the pinned literal, the
    // imported array, and the generated file's own text. A truncated or empty
    // list fails here instead of agreeing with everything below.
    expect(MANIFEST_VECTORS.length).toBe(EXPECTED_VECTOR_COUNT);
    expect(countVectorsInGeneratedSource()).toBe(EXPECTED_VECTOR_COUNT);
    expect(new Set(MANIFEST_VECTORS.map(vector => vector.id)).size).toBe(EXPECTED_VECTOR_COUNT);

    // Both directions are present, so agreement is not agreement about a
    // constant: a parser that refused everything would match a rejected-only
    // list perfectly.
    const accepted = MANIFEST_VECTORS.filter(vector => vector.outcome === 'accepted').length;
    const rejected = MANIFEST_VECTORS.filter(vector => vector.outcome === 'rejected').length;
    expect(accepted).toBeGreaterThanOrEqual(4);
    expect(rejected).toBeGreaterThanOrEqual(15);
    expect(accepted + rejected).toBe(EXPECTED_VECTOR_COUNT);
  });

  it('reaches the generated outcome for every vector, in the page, from the shipped bundle', async () => {
    const inputs = MANIFEST_VECTORS.map(vector => ({ id: vector.id, input: vector.input }));
    const observed = await requirePage().evaluate(
      payload => (window as unknown as C3Window).__c3.runVectors(payload),
      inputs,
    );

    expect(observed.length, 'the page answered about every vector').toBe(EXPECTED_VECTOR_COUNT);
    const parted = disagreements([...MANIFEST_VECTORS], observed);
    expect(parted, JSON.stringify(parted, null, 2)).toEqual([]);

    // The canonical bytes AND the hash were both checked, in both directions.
    // Asserted rather than assumed, because `disagreements` reports nothing for
    // an outcome shape it never saw.
    const acceptedSeen = observed.filter(outcome => outcome.outcome === 'accepted');
    const rejectedSeen = observed.filter(outcome => outcome.outcome === 'rejected');
    expect(acceptedSeen.length).toBe(
      MANIFEST_VECTORS.filter(vector => vector.outcome === 'accepted').length,
    );
    expect(rejectedSeen.length).toBe(
      MANIFEST_VECTORS.filter(vector => vector.outcome === 'rejected').length,
    );
    // Every accepted outcome carried a 64-hex SHA-256 the page computed itself.
    for (const outcome of acceptedSeen) {
      if (outcome.outcome !== 'accepted') continue;
      expect(outcome.hash, `${outcome.id} hash shape`).toMatch(/^[0-9a-f]{64}$/);
    }
  });

  it('control: a tampered input in the same page is reported as a disagreement', async () => {
    // THE CONTROL for the arm above. The comparison is the same function; only
    // the bytes the page is asked about change. Each mutation must move the
    // outcome in a DIFFERENT direction, so all three of the shapes a drift
    // could take are shown to be detected rather than one of them.
    const tamperings: ReadonlyArray<{
      id: string;
      reason: DisagreementReason;
      mutate: (input: string) => string;
      why: string;
    }> = [
      {
        id: 'accepted_one_tool',
        reason: 'canonical_differs',
        mutate: input => input.replace('"max_result_bytes":65536', '"max_result_bytes":65537'),
        why: 'still accepted, but the canonical bytes and therefore the hash move',
      },
      {
        id: 'accepted_one_tool',
        reason: 'expected_accepted_but_refused',
        mutate: input =>
          input.replace('"read_write_class":"read"', '"read_write_class":"read","egress":"x"'),
        why: 'an undeclared member turns an accepted manifest into a refusal',
      },
      {
        id: 'rejected_duplicate_key',
        reason: 'expected_refusal_but_accepted',
        mutate: input =>
          input.replace(
            '"egress_class":"none","egress_class":"site-writeback"',
            '"egress_class":"none"',
          ),
        why: 'removing the duplicate key turns a refusal into an accepted manifest',
      },
    ];

    const reported: DisagreementReason[] = [];
    for (const tampering of tamperings) {
      const vector = MANIFEST_VECTORS.find(candidate => candidate.id === tampering.id);
      expect(vector, `the control's base vector ${tampering.id} exists`).toBeDefined();
      if (vector === undefined) continue;

      const mutated = tampering.mutate(vector.input);
      // A mutation that did not change the bytes is a control that proves
      // nothing, so the edit itself is asserted to have landed.
      expect(mutated, `${tampering.id}: ${tampering.why}`).not.toBe(vector.input);

      const observed = await requirePage().evaluate(
        payload => (window as unknown as C3Window).__c3.runVectors(payload),
        [{ id: vector.id, input: mutated }],
      );
      const parted = disagreements([vector], observed);
      expect(
        parted.map(entry => entry.reason),
        `${tampering.id} (${tampering.why}) must be reported, not tolerated`,
      ).toContain(tampering.reason);
      reported.push(...parted.map(entry => entry.reason));
    }

    // All three directions fired, in this run.
    expect(new Set(reported)).toEqual(
      new Set<DisagreementReason>([
        'canonical_differs',
        'hash_differs',
        'expected_accepted_but_refused',
        'expected_refusal_but_accepted',
      ]),
    );

    // And the unmodified vector still agrees afterwards, so the control did not
    // leave the page in a state that would fail anything.
    const base = MANIFEST_VECTORS.find(vector => vector.id === 'accepted_one_tool');
    if (base === undefined) throw new Error('accepted_one_tool is absent');
    const again = await requirePage().evaluate(
      payload => (window as unknown as C3Window).__c3.runVectors(payload),
      [{ id: base.id, input: base.input }],
    );
    expect(disagreements([base], again)).toEqual([]);
  });

  it('@agent-harbor/embed initializes against a consented vector document, and refuses one that disagrees', async () => {
    // `accepted_one_tool` declares one tool, `read_doc`, with one required
    // string property `id`. This is the site-side declaration that agrees with
    // it. `initSiteEnforcement` reaches `parseToolManifest` through
    // `readConsentedManifest`, so this arm is the embed SDK's own path into the
    // parser, running from `@agent-harbor/embed`'s shipped dist on this origin.
    const vector = MANIFEST_VECTORS.find(candidate => candidate.id === 'accepted_one_tool');
    if (vector === undefined || vector.outcome !== 'accepted') {
      throw new Error('accepted_one_tool must be an accepted vector');
    }
    const agreeing = {
      tools: [
        {
          name: 'read_doc',
          parameters: [{ name: 'id', type: 'string', required: true }],
          maxCallsPerWindow: 10,
        },
      ],
      rateLimitWindowMs: 1_000,
    };

    const accepted = await requirePage().evaluate(
      payload =>
        (window as unknown as C3Window).__c3.initSiteEnforcement(
          payload.manifest,
          payload.document,
        ),
      { manifest: agreeing, document: vector.input },
    );
    expect(accepted.ok, JSON.stringify(accepted)).toBe(true);
    if (accepted.ok) {
      // The SDK's own reading of the consented document is the canonical form
      // the Rust parser measured — not a second canonicalization.
      expect(accepted.consentedCanonicalJson).toBe(vector.canonical);
      expect(accepted.consentedTools).toEqual([
        { name: 'read_doc', parameters: [{ name: 'id', type: 'string', required: true }] },
      ]);
    }

    // THE CONTROL for this arm: one parameter type changed on the site side.
    // Initialization must refuse, and it must refuse by NAMING the parting
    // rather than reporting "some defect".
    const disagreeing = {
      tools: [
        {
          name: 'read_doc',
          parameters: [{ name: 'id', type: 'number', required: true }],
          maxCallsPerWindow: 10,
        },
      ],
      rateLimitWindowMs: 1_000,
    };
    const refused = await requirePage().evaluate(
      payload =>
        (window as unknown as C3Window).__c3.initSiteEnforcement(
          payload.manifest,
          payload.document,
        ),
      { manifest: disagreeing, document: vector.input },
    );
    expect(refused.ok, 'a site manifest that disagrees with consent must not initialize').toBe(
      false,
    );
    if (!refused.ok) {
      expect(refused.refusal.kind).toBe('manifest_disagrees_with_consent');
      expect(JSON.stringify(refused.refusal.defects)).toContain('type_disagrees');
    }
  });
});
