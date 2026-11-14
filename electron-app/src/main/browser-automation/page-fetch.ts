/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `init` of a script's `browser.fetch(url, init)`, validated before the
 * host checks it against the profile's site modes and sends it from the page
 * (specs/Browser-Automation/Browser-Command.md § Site modes).
 *
 * The site-mode check reads the request's method, and the page's `fetch`
 * sends whatever init it is given. Both must see the same request. A script's
 * `init` crosses into the host as parsed JSON, which may carry an own
 * `"__proto__"` key (`JSON.parse('{"__proto__":{"method":"POST"}}')`), an
 * accessor-free object whose `method` is not a string, or keys `fetch` reads
 * that the check never looked at. Embedded in the page as object-literal
 * source, `{"__proto__": {...}}` sets the literal's prototype
 * (ECMA-262 § 13.2.5.5, "__proto__ Property Names in Object Initializers":
 * https://tc39.es/ecma262/#sec-__proto__-property-names-in-object-initializers),
 * so `init.method` would read `"POST"` from it in the page while the host's
 * own copy has no `method` and is checked as a `GET`.
 *
 * So the host builds the init the page uses here: a null-prototype copy of
 * an allowlisted set of `RequestInit` members (https://fetch.spec.whatwg.org/#requestinit),
 * each type-checked, and hands it to the page as JSON *data*
 * ({@link pageFetchScript}: the page parses a string literal, which never
 * sets a prototype), never as object-literal source. The method the site
 * modes are checked against ({@link PageFetchRequest.methods}) is exactly
 * the method that copy sends, plus any method-override header the server
 * may honour instead of it.
 *
 * Pure: no Electron import, unit-tested in `__tests__/page-fetch.test.ts`.
 */

/** Why a `browser.fetch` init was refused. */
export class PageFetchInitError extends Error {
  constructor(message: string) {
    super(`browser.fetch: ${message}`);
    this.name = 'PageFetchInitError';
  }
}

/** The validated request a page `fetch` sends. */
export interface PageFetchRequest {
  /** The init the page passes to `fetch`, with a null prototype. */
  init: Record<string, unknown>;
  /**
   * Every method the request may be taken for: the init's method (default
   * `GET`), and the value of each method-override header it carries. The
   * site modes must permit all of them.
   */
  methods: string[];
}

/**
 * RFC 9110 § 5.6.2 `token`, the grammar of a method
 * (https://www.rfc-editor.org/rfc/rfc9110#section-9.1) and of a header name
 * (https://www.rfc-editor.org/rfc/rfc9110#section-5.1).
 */
const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

/**
 * Header names that ask a server to treat the request as another method
 * (the de-facto `X-HTTP-Method-Override` family). A read-only site that
 * honours one would take a `GET` carrying `POST` here for a `POST`.
 */
const METHOD_OVERRIDE_HEADERS = new Set([
  'x-http-method-override',
  'x-http-method',
  'x-method-override',
]);

/** `RequestInit` members a script may set, with the values each accepts. */
const ENUMERATED: Readonly<Record<string, readonly string[]>> = {
  mode: ['cors', 'no-cors', 'same-origin'],
  credentials: ['omit', 'same-origin', 'include'],
  cache: ['default', 'no-store', 'reload', 'no-cache', 'force-cache', 'only-if-cached'],
  redirect: ['follow', 'error', 'manual'],
  referrerPolicy: [
    '',
    'no-referrer',
    'no-referrer-when-downgrade',
    'same-origin',
    'origin',
    'strict-origin',
    'origin-when-cross-origin',
    'strict-origin-when-cross-origin',
    'unsafe-url',
  ],
};
const STRING_MEMBERS = new Set(['body', 'referrer', 'integrity']);
const BOOLEAN_MEMBERS = new Set(['keepalive']);
const ALLOWED_MEMBERS = new Set([
  'method',
  'headers',
  ...Object.keys(ENUMERATED),
  ...STRING_MEMBERS,
  ...BOOLEAN_MEMBERS,
]);

/** Upper bound on header entries, so a script cannot make the page script huge. */
const MAX_HEADERS = 100;

/** Whether `value` is an ordinary object: `Object.prototype` or no prototype. */
function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

/** The own keys of `value`, refusing symbols and accessors. */
function ownDataKeys(value: object, what: string): string[] {
  const keys: string[] = [];
  for (const key of Reflect.ownKeys(value)) {
    if (typeof key !== 'string') {
      throw new PageFetchInitError(`${what} has a symbol key`);
    }
    const descriptor = Object.getOwnPropertyDescriptor(value, key);
    if (!descriptor || !('value' in descriptor)) {
      throw new PageFetchInitError(`${what}.${key} is not a plain value`);
    }
    keys.push(key);
  }
  return keys;
}

/** Validate `raw` headers into `[name, value]` pairs. */
function validateHeaders(raw: unknown): [string, string][] {
  let entries: [unknown, unknown][];
  if (Array.isArray(raw)) {
    entries = raw.map(pair => {
      if (!Array.isArray(pair) || pair.length !== 2) {
        throw new PageFetchInitError('init.headers entries must be [name, value] pairs');
      }
      return [pair[0], pair[1]];
    });
  } else if (isPlainObject(raw)) {
    entries = ownDataKeys(raw, 'init.headers').map(key => [key, raw[key]]);
  } else {
    throw new PageFetchInitError('init.headers must be an object or an array of pairs');
  }
  if (entries.length > MAX_HEADERS) {
    throw new PageFetchInitError(`init.headers has more than ${MAX_HEADERS} entries`);
  }
  return entries.map(([name, value]) => {
    if (typeof name !== 'string' || !TOKEN.test(name)) {
      throw new PageFetchInitError('init.headers has an invalid header name');
    }
    if (typeof value !== 'string') {
      throw new PageFetchInitError(`init.headers.${name} must be a string`);
    }
    return [name, value];
  });
}

/**
 * Validate a script's `browser.fetch` init into the request the page sends.
 * Throws {@link PageFetchInitError} for anything that is not an ordinary
 * object of known `RequestInit` members with values of their types.
 */
export function validatePageFetchInit(raw: unknown): PageFetchRequest {
  const init = Object.create(null) as Record<string, unknown>;
  let method = 'GET';
  const methods: string[] = [];
  if (raw === undefined || raw === null) {
    init.method = method;
    return { init, methods: [method] };
  }
  if (!isPlainObject(raw)) {
    throw new PageFetchInitError('init must be a plain object');
  }
  for (const key of ownDataKeys(raw, 'init')) {
    if (!ALLOWED_MEMBERS.has(key)) {
      throw new PageFetchInitError(`init.${key} is not a supported RequestInit member`);
    }
    const value = raw[key];
    if (value === undefined) continue;
    if (key === 'method') {
      if (typeof value !== 'string' || !TOKEN.test(value)) {
        throw new PageFetchInitError('init.method must be an HTTP method token');
      }
      method = value;
    } else if (key === 'headers') {
      const headers = validateHeaders(value);
      for (const [name, headerValue] of headers) {
        if (METHOD_OVERRIDE_HEADERS.has(name.toLowerCase())) {
          methods.push(headerValue.trim());
        }
      }
      init.headers = headers;
    } else if (key in ENUMERATED) {
      if (typeof value !== 'string' || !ENUMERATED[key].includes(value)) {
        throw new PageFetchInitError(`init.${key} has an unsupported value`);
      }
      init[key] = value;
    } else if (STRING_MEMBERS.has(key)) {
      if (key === 'body' && value === null) continue;
      if (typeof value !== 'string') {
        throw new PageFetchInitError(`init.${key} must be a string`);
      }
      init[key] = value;
    } else if (BOOLEAN_MEMBERS.has(key)) {
      if (typeof value !== 'boolean') {
        throw new PageFetchInitError(`init.${key} must be a boolean`);
      }
      init[key] = value;
    }
  }
  init.method = method;
  return { init, methods: [method, ...methods] };
}

/**
 * The page script that sends `request` to `url` and resolves with
 * `{ status, headers[, body] }`. The URL and the init reach the page as one
 * JSON string literal that the page parses, so nothing in them is evaluated
 * as source and no key of theirs can set a prototype.
 */
export function pageFetchScript(
  url: string,
  request: PageFetchRequest,
  includeBody: boolean,
): string {
  const data = JSON.stringify(JSON.stringify({ url, init: request.init }));
  const bodySnippet = includeBody ? 'result.body = await response.text();' : '';
  return `(() => {
    const payload = JSON.parse(${data});
    return fetch(payload.url, payload.init).then(async response => {
      const headers = {};
      response.headers.forEach((value, key) => { headers[key] = value; });
      const result = { status: response.status, headers };
      ${bodySnippet}
      return result;
    });
  })()`;
}
