// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The Electron mirror of the intents resolver (specs/Intents.md § Where the
 * layer runs, "One resolver"): an `agent-harbor://` URL parsed into a typed
 * intent on its raw text, and decided from the origin its caller states.
 *
 * The Rust resolver (`crates/ah-intents`) is the reference. The two must not
 * drift, so both read one fixture table,
 * `crates/ah-intents/tests/fixtures/intent-links.json`, and each is tested
 * against every case of it (`__tests__/intent-resolver.test.ts` here,
 * `tests/fixture_table.rs` there). A rule changed in one place and not the
 * other fails a test.
 *
 * Every form takes a closed set of query parameters: any other parameter, a
 * repeated one, an empty query or a fragment is refused, so no parameter can
 * name or widen the origin (specs/Intents.md § Origins, "Stated, never read").
 */

import { PORTAL_PAGES, isValidTaskId, isValidTaskRouteId } from './protocol-handler';

/** Why a URL is not an intent (the Rust `ParseRefusal` codes). */
export type IntentParseRefusal =
  | 'malformed'
  | 'unknown-command'
  | 'missing-id'
  | 'invalid-id'
  | 'extra-segments'
  | 'query-not-allowed'
  | 'fragment-not-allowed'
  | 'redirect-shape'
  | 'unknown-page'
  | 'malformed-page'
  | 'invalid-surface'
  | 'surface-contradiction'
  | 'invalid-editor'
  | 'missing-parameter'
  | 'invalid-parameter'
  | 'unknown-popup';

/** An intent form, as its capability names it. */
export type IntentForm =
  | 'open-page'
  | 'session.open-popup'
  | 'account.switch'
  | 'input-command.prepare'
  | 'create';

/** One validated intent: its form and the parts a dispatcher needs. */
export type Intent =
  | {
      form: 'open-page';
      target: 'task' | 'account-limits' | 'shared' | 'portal';
      id?: string;
      page?: string;
    }
  | {
      form: 'session.open-popup';
      session: string;
      popup: 'cost' | 'context' | 'account' | 'version';
    }
  | { form: 'account.switch'; session: string; to?: string }
  | {
      form: 'input-command.prepare';
      surface: 'launcher' | 'palette';
      command: string;
      text: string;
    }
  | { form: 'create'; specBytes: number };

/** Who sent an intent, stated by the process that delivers it. */
export type IntentOrigin = 'surface' | 'extension' | 'os';

/** The settings that change how a link from `os` is decided. */
export interface LinkPolicy {
  /** `intents.from-links.session-popup`, INT-AREQ4's one named exception. */
  sessionPopup: 'open' | 'ask';
}

/** What the layer does with an intent. */
export type IntentDecision =
  | { decision: 'run' }
  | { decision: 'ask'; confirmation: 'intent' | 'switch-account' | 'create-flow' }
  | { decision: 'refuse'; reason: 'not-granted' | 'not-offered' };

/** The largest `create?spec=` payload, in bytes after decoding. */
const MAX_SPEC_BYTES = 256 * 1024;
/** The longest URL the parser reads, in bytes. */
const MAX_URL_BYTES = 3 * MAX_SPEC_BYTES + 1024;
/** The longest `input-command/prepare` text, in bytes after decoding. */
const MAX_PREPARED_TEXT_BYTES = 512;

type Parsed = { ok: true; intent: Intent } | { ok: false; refusal: IntentParseRefusal };

const refuse = (refusal: IntentParseRefusal): Parsed => ({ ok: false, refusal });
const accept = (intent: Intent): Parsed => ({ ok: true, intent });

/** Thrown inside the parser to stop at a refusal. */
class Refused extends Error {
  constructor(readonly refusal: IntentParseRefusal) {
    super(refusal);
  }
}

/** Whether `ch` is whitespace or a control character (Rust `is_whitespace || is_control`). */
function isControlOrSpace(ch: string): boolean {
  return /\s/u.test(ch) || /\p{Cc}/u.test(ch);
}

/** Decode `%XX` escapes exactly once (and `+` as a space in a query). */
function percentDecode(text: string, plusIsSpace: boolean): string | null {
  const bytes: number[] = [];
  const raw = Buffer.from(text, 'utf8');
  for (let i = 0; i < raw.length; ) {
    const byte = raw[i]!;
    if (byte === 0x25) {
      const hex = raw.subarray(i + 1, i + 3).toString('latin1');
      if (!/^[0-9a-fA-F]{2}$/.test(hex)) return null;
      bytes.push(parseInt(hex, 16));
      i += 3;
    } else if (byte === 0x2b && plusIsSpace) {
      bytes.push(0x20);
      i += 1;
    } else {
      bytes.push(byte);
      i += 1;
    }
  }
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(Uint8Array.from(bytes));
  } catch {
    return null;
  }
}

/** The decoded path segments; one trailing `/` allowed. */
function splitPath(path: string): string[] {
  let body = path.startsWith('/') ? path.slice(1) : path;
  if (body.endsWith('/')) body = body.slice(0, -1);
  if (body === '') return [];
  return body.split('/').map(segment => {
    if (segment === '') throw new Refused('redirect-shape');
    const decoded = percentDecode(segment, false);
    if (decoded === null) throw new Refused('malformed');
    if (decoded === '.' || decoded === '..') throw new Refused('redirect-shape');
    return decoded;
  });
}

/** A link's query parameters, decoded, each named at most once. */
class Params {
  constructor(readonly pairs: [string, string][]) {}

  static parse(query: string | null): Params {
    if (query === null) return new Params([]);
    if (query === '') throw new Refused('query-not-allowed');
    const pairs: [string, string][] = [];
    for (const pair of query.split('&')) {
      if (pair === '') throw new Refused('query-not-allowed');
      const at = pair.indexOf('=');
      const [rawKey, rawValue] = at === -1 ? [pair, ''] : [pair.slice(0, at), pair.slice(at + 1)];
      const key = percentDecode(rawKey, true);
      const value = percentDecode(rawValue, true);
      if (key === null || value === null) throw new Refused('malformed');
      if (pairs.some(([seen]) => seen === key)) throw new Refused('query-not-allowed');
      pairs.push([key, value]);
    }
    return new Params(pairs);
  }

  only(allowed: readonly string[]): void {
    if (!this.pairs.every(([key]) => allowed.includes(key))) throw new Refused('query-not-allowed');
  }

  get(key: string): string | undefined {
    return this.pairs.find(([k]) => k === key)?.[1];
  }

  required(key: string): string {
    const value = this.get(key);
    if (value === undefined || value === '') throw new Refused('missing-parameter');
    return value;
  }

  linkSurface(): void {
    const value = this.get('surface');
    if (value !== undefined && value !== 'app' && value !== 'tui') {
      throw new Refused('invalid-surface');
    }
  }
}

function oneIdSegment(segments: string[]): string {
  if (segments.length === 0) throw new Refused('missing-id');
  if (segments.length > 1) throw new Refused('extra-segments');
  return segments[0]!;
}

const FEEDBACK_ID = /^[A-Za-z0-9_.:-]{1,128}$/;
const ACCOUNT_ID = /^[A-Za-z0-9_.:@-]{1,128}$/;
const EDITORS = ['vscode', 'cursor', 'windsurf', 'ask'];

function isAbsoluteOrigin(origin: string): boolean {
  const at = origin.indexOf('://');
  if (at === -1) return false;
  const scheme = origin.slice(0, at);
  if (scheme !== 'http' && scheme !== 'https') return false;
  let authority = origin.slice(at + 3);
  if (authority.endsWith('/')) authority = authority.slice(0, -1);
  return authority !== '' && /^[A-Za-z0-9.:[\]-]+$/.test(authority);
}

function parseTask(segments: string[], params: Params): Intent {
  params.only([
    'tui',
    'feedback',
    'ide',
    'session',
    'workspace',
    'host',
    'container',
    'devcontainerWorkspace',
    'surface',
  ]);
  const id = oneIdSegment(segments);
  if (!isValidTaskRouteId(id)) throw new Refused('invalid-id');
  const tui = params.get('tui');
  const launchTui = tui === '1' || tui === 'true';
  const feedback = params.get('feedback');
  if (feedback !== undefined && !FEEDBACK_ID.test(feedback)) throw new Refused('invalid-id');
  const ide = params.get('ide');
  if (ide !== undefined && !EDITORS.includes(ide)) throw new Refused('invalid-editor');
  params.linkSurface();
  if (launchTui && params.get('surface') === 'tui') throw new Refused('surface-contradiction');
  return { form: 'open-page', target: 'task', id };
}

function parseShared(segments: string[], params: Params): Intent {
  params.only(['st', 'host', 'owner', 'scope', 'surface']);
  const id = oneIdSegment(segments);
  if (!isValidTaskId(id)) throw new Refused('invalid-id');
  const host = params.get('host');
  if (host !== undefined && !isAbsoluteOrigin(host)) throw new Refused('invalid-parameter');
  params.linkSurface();
  return { form: 'open-page', target: 'shared', id };
}

function parseAccountLimits(segments: string[], params: Params): Intent {
  if (segments.length > 0) throw new Refused('extra-segments');
  params.only(['surface']);
  params.linkSurface();
  return { form: 'open-page', target: 'account-limits', page: 'account-limits' };
}

function parsePortal(segments: string[], params: Params): Intent {
  if (segments.length === 0) throw new Refused('malformed-page');
  if (segments.length > 1) throw new Refused('extra-segments');
  const name = segments[0]!;
  if (!/^[a-z0-9-]{1,64}$/.test(name)) {
    throw new Refused(/[:@/?]/.test(name) ? 'redirect-shape' : 'malformed-page');
  }
  const page = PORTAL_PAGES.find(entry => entry.page === name);
  if (!page) throw new Refused('unknown-page');
  params.only(['surface']);
  params.linkSurface();
  return page.page === 'account-limits'
    ? { form: 'open-page', target: 'account-limits', page: page.page }
    : { form: 'open-page', target: 'portal', page: page.page };
}

function parseSession(segments: string[], params: Params): Intent {
  params.only([]);
  if (segments.length === 0) throw new Refused('missing-id');
  const [id, kind, popup] = segments;
  if (segments.length >= 2 && kind !== 'popup') throw new Refused('extra-segments');
  if (segments.length > 3) throw new Refused('extra-segments');
  if (segments.length < 3) throw new Refused('missing-parameter');
  if (!isValidTaskId(id!)) throw new Refused('invalid-id');
  if (popup !== 'cost' && popup !== 'context' && popup !== 'account' && popup !== 'version') {
    throw new Refused('unknown-popup');
  }
  return { form: 'session.open-popup', session: id!, popup };
}

function parseAccount(segments: string[], params: Params): Intent {
  if (segments.length === 0) throw new Refused('missing-parameter');
  if (segments.length > 1 || segments[0] !== 'switch') throw new Refused('extra-segments');
  params.only(['session', 'to']);
  const session = params.required('session');
  if (!isValidTaskId(session)) throw new Refused('invalid-id');
  const to = params.get('to');
  if (to !== undefined && !ACCOUNT_ID.test(to)) throw new Refused('invalid-id');
  return { form: 'account.switch', session, ...(to !== undefined ? { to } : {}) };
}

/** The command name a prepared text starts with, or `null`. */
function preparedCommandName(text: string): string | null {
  if (Buffer.byteLength(text, 'utf8') > MAX_PREPARED_TEXT_BYTES) return null;
  // No control character (Rust `char::is_control`, the Unicode category Cc).
  if (/\p{Cc}/u.test(text)) return null;
  if (!text.startsWith('/')) return null;
  const name = text.slice(1).split(' ')[0] ?? '';
  return /^[a-z0-9][a-z0-9-]{0,63}$/.test(name) ? name : null;
}

function parseInputCommand(segments: string[], params: Params): Intent {
  if (segments.length === 0) throw new Refused('missing-parameter');
  if (segments.length > 1 || segments[0] !== 'prepare') throw new Refused('extra-segments');
  params.only(['surface', 'text']);
  const surface = params.required('surface');
  if (surface !== 'launcher' && surface !== 'palette') throw new Refused('invalid-surface');
  const text = params.required('text');
  const command = preparedCommandName(text);
  if (command === null) throw new Refused('invalid-parameter');
  return { form: 'input-command.prepare', surface, command, text };
}

function parseCreate(segments: string[], params: Params): Intent {
  if (segments.length > 0) throw new Refused('extra-segments');
  params.only(['spec']);
  const spec = params.required('spec');
  const specBytes = Buffer.byteLength(spec, 'utf8');
  if (specBytes > MAX_SPEC_BYTES) throw new Refused('invalid-parameter');
  return { form: 'create', specBytes };
}

/** Parse `url` into an intent, or say why it is not one (Rust `parse_intent`). */
export function parseIntent(url: string): Parsed {
  const trimmed = url.trim();
  if (trimmed === '' || Buffer.byteLength(trimmed, 'utf8') > MAX_URL_BYTES)
    return refuse('malformed');
  const at = trimmed.indexOf('://');
  if (at === -1) return refuse('malformed');
  if (trimmed.slice(0, at).toLowerCase() !== 'agent-harbor') return refuse('malformed');
  const rest = trimmed.slice(at + 3);
  if (rest.includes('\\') || [...rest].some(isControlOrSpace)) return refuse('redirect-shape');
  if (rest.includes('#')) return refuse('fragment-not-allowed');
  const hostEnd = rest.search(/[/?]/);
  const host = hostEnd === -1 ? rest : rest.slice(0, hostEnd);
  const afterHost = hostEnd === -1 ? '' : rest.slice(hostEnd);
  if (/[:@]/.test(host)) return refuse('malformed');
  const q = afterHost.indexOf('?');
  const path = q === -1 ? afterHost : afterHost.slice(0, q);
  const query = q === -1 ? null : afterHost.slice(q + 1);
  try {
    const segments = splitPath(path);
    const params = Params.parse(query);
    switch (host) {
      case 'task':
        return accept(parseTask(segments, params));
      case 'shared':
        return accept(parseShared(segments, params));
      case 'account-limits':
        return accept(parseAccountLimits(segments, params));
      case 'portal':
        return accept(parsePortal(segments, params));
      case 'session':
        return accept(parseSession(segments, params));
      case 'account':
        return accept(parseAccount(segments, params));
      case 'input-command':
        return accept(parseInputCommand(segments, params));
      case 'create':
        return accept(parseCreate(segments, params));
      default:
        return refuse('unknown-command');
    }
  } catch (err) {
    if (err instanceof Refused) return refuse(err.refusal);
    throw err;
  }
}

/**
 * Decide `intent` from `origin` (Rust `decide`; specs/Intents.md § Deciding).
 * `granted` is read only for an Extension origin.
 */
export function decideIntent(
  intent: Intent,
  origin: IntentOrigin,
  granted: boolean,
  policy: LinkPolicy,
): IntentDecision {
  const form = intent.form;
  if (origin === 'extension') {
    if (form === 'create') return { decision: 'refuse', reason: 'not-offered' };
    return granted ? { decision: 'run' } : { decision: 'refuse', reason: 'not-granted' };
  }
  if (form === 'account.switch') return { decision: 'ask', confirmation: 'switch-account' };
  if (form === 'create') return { decision: 'ask', confirmation: 'create-flow' };
  if (origin === 'surface') return { decision: 'run' };
  if (form === 'open-page') return { decision: 'run' };
  if (form === 'session.open-popup') {
    return policy.sessionPopup === 'open'
      ? { decision: 'run' }
      : { decision: 'ask', confirmation: 'intent' };
  }
  return { decision: 'ask', confirmation: 'intent' };
}
