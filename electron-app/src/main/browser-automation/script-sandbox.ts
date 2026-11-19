/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The isolation boundary of `ah browser run-script`
 * (`specs/Browser-Automation/Browser-Command.md` § "Sandboxing and safety").
 *
 * An agent's script used to run in `node:vm` inside the Electron main process,
 * with host objects (`Buffer`, timers, the `browser` and `ah` globals) placed
 * in its context. Every host function's `constructor` is the host realm's
 * `Function`, so `Buffer.constructor("return process")()` returned the main
 * process's Node.js `process`. Node documents that `node:vm` "is not a security
 * mechanism" (https://nodejs.org/api/vm.html), and it was not one here
 * (recorded as issues/2026-11-13-a-run-script-script-reaches-the-electron-hosts-node-process-through-its-injected-globals.org, closed by this module).
 *
 * Now each run gets a fresh, hidden, **sandboxed renderer process**: a
 * `BrowserWindow` with `sandbox: true`, `contextIsolation: true`, no Node
 * integration and no preload (https://www.electronjs.org/docs/latest/tutorial/sandbox,
 * https://www.electronjs.org/docs/latest/tutorial/context-isolation). The
 * script runs in that renderer's main world, which has web APIs only; it has
 * no `process`, `require` or host object of any kind, because nothing of the
 * main process is ever placed in its realm. Chromium's OS-level sandbox
 * confines the process itself. The window's session is in memory and
 * dedicated to scripts: it cancels every request (no network of its own: the
 * page's network goes through `browser.*`, under the site modes), denies
 * every permission, and the window cannot navigate or open windows. WebRTC,
 * which neither the session's request hook nor the CSP governs, sends no UDP
 * and only proxied TCP, to a proxy that does not exist.
 *
 * The `browser`, `ah`, `console` and `Buffer` globals are created *inside*
 * the renderer by a bootstrap source (below), as thin stubs that marshal each
 * call to the main process. Only strings cross the boundary, through
 * `webContents.executeJavaScript`
 * (https://www.electronjs.org/docs/latest/api/web-contents#contentsexecutejavascriptcode-usergesture):
 *
 * - renderer → main: the main process long-polls `<channel>.next()`, whose
 *   promise resolves with a JSON string holding a batch of messages
 *   (`call`, `console`, `done`);
 * - main → renderer: `<channel>.settle(id, ok, "<JSON>")` answers one call.
 *
 * The main process parses every message as untrusted input and dispatches a
 * call only to a method on an explicit allowlist; a malformed message ends
 * the run. Values and errors are rebuilt as fresh objects of the renderer's
 * realm by the stubs, so no object, prototype or constructor of the main
 * process is reachable from the script.
 *
 * Alternatives that were not taken:
 *
 * - **ShadowRealm.** When this was chosen (Electron 33, V8 13.0) it existed
 *   only behind `--harmony-shadow-realm`; it was not shipped. It would also still
 *   run in the main process: a V8 bug would be a full escape.
 * - **`utilityProcess` / a Node child process.** It is a full Node.js
 *   process; Node's permission model is explicitly not a sandbox against
 *   malicious code (https://nodejs.org/api/permissions.html), so isolating
 *   the script there would need the same kind of sandbox this renderer
 *   already gets from Chromium.
 * - **A hardened `node:vm` bridge** that passes only primitives. Node keeps
 *   saying vm is not a boundary, and the history of vm2 escapes shows how
 *   hard that is to get right; a separate process is a boundary by design.
 */

import { app, BrowserWindow, session, type Session, type WebContents } from 'electron';

/** The global through which the bootstrap and the main process talk. */
const CHANNEL = '__ahScriptChannel';

/** The partition of the scripts' session (in memory: no `persist:` prefix). */
const SANDBOX_PARTITION = 'ah-browser-script-sandbox';

/** Upper bound on one batch of messages from the renderer. */
const MAX_BATCH_CHARS = 64 * 1024 * 1024;

/**
 * The `browser.*` methods a script may call, and whether the script sees each
 * as synchronous (it returns at once and its error, if any, surfaces on the
 * next call or at the end of the run).
 */
export const SANDBOX_BROWSER_METHODS: Readonly<Record<string, 'async' | 'sync'>> = Object.freeze({
  goto: 'async',
  dom: 'async',
  screenshot: 'async',
  evaluate: 'async',
  popups: 'async',
  evaluatePopup: 'async',
  fetch: 'async',
  network: 'async',
  clearNetwork: 'sync',
  click: 'async',
  type: 'async',
  selectOption: 'async',
  setInputFiles: 'async',
  waitFor: 'async',
  waitForText: 'async',
  cookies: 'async',
  artifact: 'async',
  dispose: 'async',
});

/** The `ah.*` methods a script may call (see SANDBOX_BROWSER_METHODS). */
export const SANDBOX_AH_METHODS: Readonly<Record<string, 'async' | 'sync'>> = Object.freeze({
  requestHumanAttention: 'async',
  reportHandoffOutcome: 'sync',
  solveCaptcha: 'async',
});

/** What a sandboxed run calls back into. */
export interface ScriptSandboxHost {
  /**
   * Run `browser.<method>` / `ah.<method>` with JSON arguments. Returns (or
   * resolves with) a JSON-serialisable value, or throws an error whose
   * `code`, `message` and `refusal` the script sees.
   */
  call(namespace: 'browser' | 'ah', method: string, args: unknown[]): unknown;
  /** A `console.*` line of the script. */
  console(level: string, text: string): void;
  /** Whether a handoff has started in this run (`ah.reportHandoffOutcome`'s check). */
  hasHandoff(): boolean;
}

/** One run's inputs. */
export interface ScriptSandboxRun {
  script: string;
  /** `browser.profile`, as a data snapshot. */
  profile: { name: string; root: string };
  /** Cap on the sandbox renderer's working-set growth, in bytes. */
  memoryCapBytes?: number;
}

/** An error crossing the boundary, as data. */
export interface SandboxErrorData {
  code?: string;
  message: string;
  refusal?: unknown;
  cause?: string;
}

/** The error a script's run ends with, rebuilt in the main process. */
export class SandboxScriptError extends Error {
  readonly code?: string;
  readonly refusal?: unknown;

  constructor(data: SandboxErrorData) {
    super(data.message);
    this.name = 'SandboxScriptError';
    if (data.code !== undefined) this.code = data.code;
    if (data.refusal !== undefined) this.refusal = data.refusal;
  }
}

function sandboxError(code: string, message: string): SandboxScriptError {
  return new SandboxScriptError({ code, message });
}

/** An error thrown by a host method, as the data the script receives. */
export function errorToSandboxData(error: unknown): SandboxErrorData {
  const record = (typeof error === 'object' && error !== null ? error : {}) as {
    code?: unknown;
    message?: unknown;
    refusal?: unknown;
    cause?: unknown;
  };
  const data: SandboxErrorData = {
    message:
      typeof record.message === 'string'
        ? record.message
        : error instanceof Error
          ? error.message
          : String(error),
  };
  if (typeof record.code === 'string') data.code = record.code;
  if (record.refusal !== undefined) {
    try {
      data.refusal = JSON.parse(JSON.stringify(record.refusal));
    } catch {
      // A refusal is plain data; anything else is dropped.
    }
  }
  if (record.cause instanceof Error) data.cause = record.cause.message;
  else if (typeof record.cause === 'string') data.cause = record.cause;
  return data;
}

/** A parsed, validated message from the renderer. */
export type SandboxMessage =
  | { t: 'call'; id: number; ns: 'browser' | 'ah'; method: string; args: unknown[] }
  | { t: 'console'; level: string; text: string }
  | { t: 'done'; ok: true; result: unknown }
  | { t: 'done'; ok: false; error: SandboxErrorData };

/**
 * Parse one batch the renderer sent. Throws on anything that is not exactly
 * the protocol: the renderer runs the agent's code and may send anything.
 */
export function parseSandboxBatch(raw: unknown): SandboxMessage[] {
  if (typeof raw !== 'string') throw new Error('the batch is not a string');
  if (raw.length > MAX_BATCH_CHARS) throw new Error('the batch is too large');
  const parsed: unknown = JSON.parse(raw);
  if (!Array.isArray(parsed)) throw new Error('the batch is not an array');
  return parsed.map(parseSandboxMessage);
}

function parseSandboxMessage(message: unknown): SandboxMessage {
  if (typeof message !== 'object' || message === null || Array.isArray(message)) {
    throw new Error('a message is not an object');
  }
  const m = message as Record<string, unknown>;
  switch (m.t) {
    case 'call': {
      if (typeof m.id !== 'number' || !Number.isSafeInteger(m.id) || m.id < 0) {
        throw new Error('a call has no valid id');
      }
      if (m.ns !== 'browser' && m.ns !== 'ah') throw new Error('a call has no valid namespace');
      if (typeof m.method !== 'string') throw new Error('a call has no method');
      if (!Array.isArray(m.args)) throw new Error('a call has no argument list');
      return { t: 'call', id: m.id, ns: m.ns, method: m.method, args: m.args };
    }
    case 'console':
      if (typeof m.level !== 'string' || typeof m.text !== 'string') {
        throw new Error('a console message is malformed');
      }
      return { t: 'console', level: m.level.slice(0, 16), text: m.text };
    case 'done':
      if (m.ok === true) {
        if (typeof m.result !== 'string') throw new Error('a result is not JSON text');
        return { t: 'done', ok: true, result: JSON.parse(m.result) };
      }
      if (m.ok === false) {
        const error = m.error as Record<string, unknown> | null | undefined;
        if (typeof error !== 'object' || error === null || typeof error.message !== 'string') {
          throw new Error('an error is malformed');
        }
        const data: SandboxErrorData = { message: error.message };
        if (typeof error.code === 'string') data.code = error.code;
        if (error.refusal !== undefined) data.refusal = error.refusal;
        if (typeof error.cause === 'string') data.cause = error.cause;
        return { t: 'done', ok: false, error: data };
      }
      throw new Error('a done message is malformed');
    default:
      throw new Error('a message has an unknown type');
  }
}

/** Whether `ns.method` is on the allowlist. */
export function isAllowedSandboxMethod(ns: 'browser' | 'ah', method: string): boolean {
  const table = ns === 'browser' ? SANDBOX_BROWSER_METHODS : SANDBOX_AH_METHODS;
  return Object.prototype.hasOwnProperty.call(table, method);
}

/** The CSP of the sandbox page: script only, nothing loaded, nothing sent. */
const SANDBOX_CSP =
  "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval'; connect-src 'none'; " +
  "img-src 'none'; style-src 'none'; frame-src 'none'; worker-src 'none'; " +
  "form-action 'none'; base-uri 'none'";

/** The sandbox's page: a `data:` URL, so its origin is opaque (no storage). */
export const SANDBOX_PAGE_URL = `data:text/html;charset=utf-8,${encodeURIComponent(
  `<!doctype html><meta http-equiv="Content-Security-Policy" content="${SANDBOX_CSP}"><title>ah script</title>`,
)}`;

/**
 * The renderer side of the channel and the script's globals. Kept as source
 * text (not a serialised function) so no bundler helper leaks into it.
 * `__CONFIG__` is replaced with a JSON string literal.
 */
const BOOTSTRAP_SOURCE = String.raw`(() => {
  "use strict";
  const config = JSON.parse(__CONFIG__);
  const G = globalThis;
  // Intrinsics captured before the agent's code runs, so a script that
  // replaces them only breaks its own run.
  const jsonParse = JSON.parse;
  const jsonStringify = JSON.stringify;
  const ErrorCtor = Error;
  const PromiseCtor = Promise;
  const MapCtor = Map;
  const StringCtor = String;
  const ArrayIsArray = Array.isArray;
  const objectFreeze = Object.freeze;
  const defineProperty = Object.defineProperty;
  const Uint8ArrayCtor = Uint8Array;
  const TextEncoderCtor = TextEncoder;
  const TextDecoderCtor = TextDecoder;
  const btoaFn = btoa;
  const atobFn = atob;
  const AsyncFunction = (async () => {}).constructor;

  let outbox = [];
  let waiting = null;
  let nextId = 1;
  const pending = new MapCtor();
  let deferredError = null;
  let handoffSeen = false;

  const flush = () => {
    if (waiting !== null && outbox.length > 0) {
      const batch = "[" + outbox.join(",") + "]";
      outbox = [];
      const resolve = waiting;
      waiting = null;
      resolve(batch);
    }
  };
  const post = message => {
    outbox[outbox.length] = jsonStringify(message);
    flush();
  };

  const makeError = data => {
    const error = new ErrorCtor(StringCtor(data && data.message));
    if (data && typeof data.code === "string") error.code = data.code;
    if (data && data.refusal !== undefined) error.refusal = data.refusal;
    if (data && typeof data.cause === "string") error.cause = data.cause;
    return error;
  };
  const errorData = error => {
    const data = { message: StringCtor(error && error.message !== undefined ? error.message : error) };
    if (error && typeof error.code === "string") data.code = error.code;
    try {
      if (error && error.refusal !== undefined) data.refusal = jsonParse(jsonStringify(error.refusal));
    } catch (_) {}
    if (error && error.cause !== undefined) {
      data.cause = StringCtor(error.cause && error.cause.message !== undefined ? error.cause.message : error.cause);
    }
    return data;
  };
  const takeDeferred = () => {
    if (deferredError !== null) {
      const error = deferredError;
      deferredError = null;
      throw error;
    }
  };

  const send = (ns, method, args, sync) => {
    let message;
    try {
      message = jsonStringify({ t: "call", id: nextId, ns, method, args });
    } catch (error) {
      const failure = makeError({ code: "INVALID_ARGUMENT", message: ns + "." + method + ": arguments must be JSON-serialisable" });
      if (sync) throw failure;
      return PromiseCtor.reject(failure);
    }
    const id = nextId;
    nextId += 1;
    const settled = new PromiseCtor((resolve, reject) => {
      pending.set(id, { resolve, reject, ns, method });
    });
    outbox[outbox.length] = message;
    flush();
    if (sync) {
      settled.then(undefined, error => {
        if (deferredError === null) deferredError = error;
      });
      return undefined;
    }
    return settled;
  };
  const asyncCall = (ns, method, args) => {
    try {
      takeDeferred();
    } catch (error) {
      return PromiseCtor.reject(error);
    }
    return send(ns, method, args, false);
  };

  // The source of a function argument of evaluate / evaluatePopup is sent,
  // never the function: the page runs it, as Playwright's page.evaluate does.
  const callSource = (fn, args) => "(" + StringCtor(fn) + ")(..." + jsonStringify(args) + ")";

  const browser = {};
  for (const method of config.browserMethods) {
    browser[method] = (...args) => asyncCall("browser", method, args);
  }
  browser.clearNetwork = () => {
    takeDeferred();
    send("browser", "clearNetwork", [], true);
  };
  browser.evaluate = (expr, ...args) =>
    asyncCall("browser", "evaluate", [typeof expr === "function" ? callSource(expr, args) : StringCtor(expr)]);
  browser.evaluatePopup = (indexOrExpr, maybeExpr, ...args) => {
    const hasIndex = typeof indexOrExpr === "number";
    const expr = hasIndex ? maybeExpr : indexOrExpr;
    const source = typeof expr === "function" ? callSource(expr, args) : StringCtor(expr);
    return asyncCall("browser", "evaluatePopup", hasIndex ? [indexOrExpr, source] : [source]);
  };
  browser.artifact = (name, body, mimeType) => {
    let encoded;
    if (typeof body === "string") {
      encoded = { text: body };
    } else if (body instanceof Uint8ArrayCtor) {
      let binary = "";
      for (let i = 0; i < body.length; i += 0x8000) {
        binary += StringCtor.fromCharCode.apply(null, body.subarray(i, i + 0x8000));
      }
      encoded = { base64: btoaFn(binary) };
    } else {
      encoded = { text: StringCtor(body) };
    }
    return asyncCall("browser", "artifact", [StringCtor(name), encoded, mimeType === undefined ? null : StringCtor(mimeType)]);
  };
  browser.profile = objectFreeze({ name: StringCtor(config.profile.name), root: StringCtor(config.profile.root) });
  objectFreeze(browser);

  const ah = objectFreeze({
    requestHumanAttention: opts =>
      asyncCall("ah", "requestHumanAttention", [opts]).then(
        value => {
          handoffSeen = true;
          return value;
        },
        error => {
          if (error && error.__handoffStarted) handoffSeen = true;
          if (error) delete error.__handoffStarted;
          throw error;
        },
      ),
    // A captcha the solver may not solve goes to the person: that is a
    // handoff, which ah.reportHandoffOutcome may then report on.
    solveCaptcha: opts =>
      asyncCall("ah", "solveCaptcha", [opts]).then(
        value => {
          if (value && value.via === "person") handoffSeen = true;
          return value;
        },
        error => {
          if (error && error.__handoffStarted) handoffSeen = true;
          if (error) delete error.__handoffStarted;
          throw error;
        },
      ),
    reportHandoffOutcome: (completed, detail) => {
      if (typeof completed !== "boolean") {
        throw makeError({ code: "INVALID_ARGUMENT", message: "ah.reportHandoffOutcome(completed): completed must be a boolean" });
      }
      if (!handoffSeen) {
        throw makeError({ code: "INVALID_ARGUMENT", message: "ah.reportHandoffOutcome: no handoff in this run" });
      }
      send("ah", "reportHandoffOutcome", [completed, typeof detail === "string" ? detail.slice(0, 500) : null], true);
    },
  });

  const logger = level => (...args) => {
    let text = "";
    for (let i = 0; i < args.length; i += 1) text += (i === 0 ? "" : " ") + StringCtor(args[i]);
    post({ t: "console", level, text });
  };
  const runConsole = objectFreeze({
    log: logger("log"),
    info: logger("info"),
    warn: logger("warn"),
    error: logger("error"),
    debug: logger("debug"),
    trace: logger("log"),
  });

  // A minimal Node-style Buffer: a Uint8Array subclass of this realm.
  const encoder = new TextEncoderCtor();
  const decoder = new TextDecoderCtor();
  const hexDigits = "0123456789abcdef";
  class Buffer extends Uint8ArrayCtor {
    static alloc(size, fill) {
      const buffer = new Buffer(size);
      if (typeof fill === "number") buffer.fill(fill);
      return buffer;
    }
    static isBuffer(value) {
      return value instanceof Buffer;
    }
    static byteLength(value, encoding) {
      return typeof value === "string" ? Buffer.from(value, encoding).length : value.byteLength;
    }
    static concat(list) {
      let total = 0;
      for (const part of list) total += part.length;
      const out = new Buffer(total);
      let offset = 0;
      for (const part of list) {
        out.set(part, offset);
        offset += part.length;
      }
      return out;
    }
    static from(value, encoding) {
      if (typeof value === "string") {
        const kind = (encoding || "utf8").toLowerCase();
        if (kind === "base64") {
          const binary = atobFn(value.replace(/[^A-Za-z0-9+/=]/g, ""));
          const out = new Buffer(binary.length);
          for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
          return out;
        }
        if (kind === "hex") {
          const out = new Buffer(value.length >> 1);
          for (let i = 0; i < out.length; i += 1) out[i] = parseInt(value.substr(i * 2, 2), 16);
          return out;
        }
        if (kind === "utf8" || kind === "utf-8") {
          const bytes = encoder.encode(value);
          const out = new Buffer(bytes.length);
          out.set(bytes);
          return out;
        }
        throw new ErrorCtor("Buffer.from: unsupported encoding " + kind);
      }
      if (value instanceof ArrayBuffer) return new Buffer(value.slice(0));
      const out = new Buffer(value.length >>> 0);
      for (let i = 0; i < out.length; i += 1) out[i] = value[i];
      return out;
    }
    toString(encoding) {
      const kind = (encoding || "utf8").toLowerCase();
      if (kind === "base64") {
        let binary = "";
        for (let i = 0; i < this.length; i += 1) binary += StringCtor.fromCharCode(this[i]);
        return btoaFn(binary);
      }
      if (kind === "hex") {
        let out = "";
        for (let i = 0; i < this.length; i += 1) out += hexDigits[this[i] >> 4] + hexDigits[this[i] & 15];
        return out;
      }
      return decoder.decode(this);
    }
    toJSON() {
      return { type: "Buffer", data: Array.from(this) };
    }
  }

  const channel = objectFreeze({
    next: () => {
      if (outbox.length > 0) {
        const batch = "[" + outbox.join(",") + "]";
        outbox = [];
        return PromiseCtor.resolve(batch);
      }
      return new PromiseCtor(resolve => {
        waiting = resolve;
      });
    },
    settle: (id, ok, json, meta) => {
      const entry = pending.get(id);
      if (entry === undefined) return;
      pending.delete(id);
      const value = jsonParse(json);
      if (ok) {
        entry.resolve(value);
      } else {
        const error = makeError(value);
        if (meta && meta.handoffStarted) error.__handoffStarted = true;
        entry.reject(error);
      }
    },
  });

  for (const [name, value] of [["browser", browser], ["ah", ah], ["console", runConsole], ["Buffer", Buffer]]) {
    defineProperty(G, name, { value, writable: false, configurable: false, enumerable: false });
  }
  defineProperty(G, ${JSON.stringify(CHANNEL)}, { value: channel, writable: false, configurable: false, enumerable: false });

  const finish = message => {
    post(message);
  };
  PromiseCtor.resolve().then(async () => {
    let fn;
    try {
      fn = new AsyncFunction('"use strict";\n' + config.script + "\n");
    } catch (error) {
      finish({ t: "done", ok: false, error: { code: "EVAL_ERROR", message: StringCtor(error && error.message) } });
      return;
    }
    let result;
    try {
      result = await fn();
      takeDeferred();
    } catch (error) {
      let data;
      try {
        data = errorData(error);
      } catch (_) {
        data = { message: "the script threw a value that cannot be read" };
      }
      finish({ t: "done", ok: false, error: data });
      return;
    }
    let json;
    try {
      json = result === undefined ? "null" : jsonStringify(result);
      if (json === undefined) json = "null";
    } catch (error) {
      finish({ t: "done", ok: false, error: { code: "EVAL_ERROR", message: "the script's result is not JSON-serialisable: " + StringCtor(error && error.message) } });
      return;
    }
    finish({ t: "done", ok: true, result: json });
  });
})();`;

/** The bootstrap source for one run. */
export function sandboxBootstrapSource(run: ScriptSandboxRun): string {
  const config = {
    script: run.script,
    profile: run.profile,
    browserMethods: Object.keys(SANDBOX_BROWSER_METHODS),
  };
  return BOOTSTRAP_SOURCE.replace('__CONFIG__', () => JSON.stringify(JSON.stringify(config)));
}

let sandboxSession: { session: Session; ready: Promise<void> } | undefined;

/**
 * A proxy nothing listens on (the discard port of the unspecified address).
 * WebRTC is neither a web request nor governed by the page's CSP: with the
 * window's WebRTC IP handling policy at `disable_non_proxied_udp`, ICE sends
 * no UDP and its TCP candidates (TURN over TCP) go through the session's
 * proxy, which is this one (loopback included), so they reach nothing either.
 * https://www.electronjs.org/docs/latest/api/web-contents#contentssetwebrtciphandlingpolicypolicy
 * https://www.electronjs.org/docs/latest/api/session#sessetproxyconfig
 */
const SANDBOX_DEAD_PROXY = 'socks5://0.0.0.0:9';

/**
 * The scripts' session: in memory, every request cancelled, every
 * permission denied, its proxy a dead end (for WebRTC, see
 * SANDBOX_DEAD_PROXY). Created once per host process; `ready` settles once
 * the proxy is in place.
 * https://www.electronjs.org/docs/latest/api/session#sessionfrompartitionpartition-options
 */
function scriptSession(): { session: Session; ready: Promise<void> } {
  if (sandboxSession !== undefined) return sandboxSession;
  const created = session.fromPartition(SANDBOX_PARTITION, { cache: false });
  created.webRequest.onBeforeRequest({ urls: ['<all_urls>'] }, (details, callback) => {
    // Only the sandbox's own page loads; nothing else leaves the session.
    callback({ cancel: details.url !== SANDBOX_PAGE_URL });
  });
  created.setPermissionRequestHandler((_webContents, _permission, callback) => callback(false));
  created.setPermissionCheckHandler?.(() => false);
  const ready = Promise.resolve(
    created.setProxy?.({
      mode: 'fixed_servers',
      proxyRules: SANDBOX_DEAD_PROXY,
      // Chromium bypasses a proxy for loopback implicitly; `<-loopback>`
      // removes that, so the daemon and remote views on 127.0.0.1 are not
      // reachable around the dead end.
      // https://chromium.googlesource.com/chromium/src/+/HEAD/net/docs/proxy.md#Implicit-bypass-rules
      proxyBypassRules: '<-loopback>',
    }),
  );
  sandboxSession = { session: created, ready };
  return sandboxSession;
}

/** The sandbox renderer's working set in bytes, when Electron reports it. */
function rendererWorkingSetBytes(webContents: WebContents): number | undefined {
  try {
    const pid = webContents.getOSProcessId?.();
    if (pid === undefined || typeof app.getAppMetrics !== 'function') return undefined;
    const metric = app.getAppMetrics().find(entry => entry.pid === pid);
    // `workingSetSize` is in kilobytes.
    // https://www.electronjs.org/docs/latest/api/structures/memory-info
    return metric === undefined ? undefined : metric.memory.workingSetSize * 1024;
  } catch {
    return undefined;
  }
}

/** A running sandboxed script. */
export interface ScriptSandboxHandle {
  /** Settles with the script's JSON result, or rejects with its error. */
  readonly result: Promise<unknown>;
  /** End the run now: the renderer is destroyed. Idempotent. */
  dispose(): void;
}

/**
 * Start `run` in a fresh sandboxed renderer. The caller bounds the run (its
 * watchdog) and must call `dispose()` when done, whatever happened.
 */
export function startSandboxedScript(
  run: ScriptSandboxRun,
  host: ScriptSandboxHost,
): ScriptSandboxHandle {
  let window: BrowserWindow | undefined;
  let finished = false;
  let fail: (error: Error) => void = () => undefined;
  const dispose = (): void => {
    finished = true;
    if (window !== undefined && !window.isDestroyed()) {
      window.destroy();
    }
  };

  const result = new Promise<unknown>((resolve, reject) => {
    const settleRun = (outcome: { ok: true; value: unknown } | { ok: false; error: Error }) => {
      if (finished) return;
      finished = true;
      if (outcome.ok) resolve(outcome.value);
      else reject(outcome.error);
    };
    fail = error => settleRun({ ok: false, error });

    const start = async (): Promise<void> => {
      const scripts = scriptSession();
      // No script runs before the session's proxy is the dead end.
      await scripts.ready;
      if (finished) return;
      window = new BrowserWindow({
        show: false,
        width: 320,
        height: 240,
        webPreferences: {
          session: scripts.session,
          sandbox: true,
          contextIsolation: true,
          nodeIntegration: false,
          nodeIntegrationInWorker: false,
          nodeIntegrationInSubFrames: false,
          webSecurity: true,
          backgroundThrottling: false,
          offscreen: true,
          devTools: false,
          spellcheck: false,
          webviewTag: false,
        },
      });
      const webContents = window.webContents;
      // No UDP for WebRTC, and its TCP only through the dead proxy.
      webContents.setWebRTCIPHandlingPolicy?.('disable_non_proxied_udp');
      webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
      webContents.on('will-navigate', event => event.preventDefault());
      webContents.on('will-redirect', event => event.preventDefault());
      webContents.on('render-process-gone', (_event, details) => {
        fail(
          sandboxError(
            'INTERNAL',
            `the script sandbox's renderer ended (${String(details?.reason ?? 'unknown')})`,
          ),
        );
      });
      await window.loadURL(SANDBOX_PAGE_URL);
      if (finished) return;
      const baseline = rendererWorkingSetBytes(webContents);
      await webContents.executeJavaScript(sandboxBootstrapSource(run), false);

      const checkMemory = (): void => {
        if (baseline === undefined || run.memoryCapBytes === undefined) return;
        const now = rendererWorkingSetBytes(webContents);
        if (now !== undefined && now - baseline > run.memoryCapBytes) {
          throw sandboxError(
            'INTERNAL',
            `browser script sandbox exceeded ${run.memoryCapBytes} byte memory growth cap`,
          );
        }
      };

      const settleCall = (id: number, ok: boolean, payload: unknown, meta?: object): void => {
        if (finished || webContents.isDestroyed()) return;
        let json: string;
        try {
          json = JSON.stringify(payload === undefined ? null : payload) ?? 'null';
        } catch (error) {
          ok = false;
          json = JSON.stringify({
            code: 'INTERNAL',
            message: `the host's answer is not JSON-serialisable: ${String(error)}`,
          });
        }
        const source = `globalThis[${JSON.stringify(CHANNEL)}].settle(${id}, ${ok}, ${JSON.stringify(
          json,
        )}, ${JSON.stringify(meta ?? null)})`;
        webContents.executeJavaScript(source, false).catch(() => undefined);
      };

      const dispatch = (message: Extract<SandboxMessage, { t: 'call' }>): void => {
        const { id, ns, method, args } = message;
        if (!isAllowedSandboxMethod(ns, method)) {
          settleCall(id, false, {
            code: 'INVALID_ARGUMENT',
            message: `${ns}.${method} is not part of the script API`,
          });
          return;
        }
        let outcome: unknown;
        try {
          outcome = host.call(ns, method, args);
        } catch (error) {
          settleCall(id, false, errorToSandboxData(error));
          return;
        }
        const handoffMeta = (): object | undefined =>
          ns === 'ah' &&
          (method === 'requestHumanAttention' || method === 'solveCaptcha') &&
          host.hasHandoff()
            ? { handoffStarted: true }
            : undefined;
        Promise.resolve(outcome).then(
          value => settleCall(id, true, value, handoffMeta()),
          error => settleCall(id, false, errorToSandboxData(error), handoffMeta()),
        );
      };

      while (!finished) {
        let raw: unknown;
        try {
          raw = await webContents.executeJavaScript(
            `globalThis[${JSON.stringify(CHANNEL)}].next()`,
            false,
          );
        } catch (error) {
          if (finished) return;
          throw sandboxError(
            'INTERNAL',
            `the script sandbox's channel failed: ${error instanceof Error ? error.message : String(error)}`,
          );
        }
        if (finished) return;
        let batch: SandboxMessage[];
        try {
          batch = parseSandboxBatch(raw);
        } catch (error) {
          throw sandboxError(
            'INTERNAL',
            `the script sandbox sent a malformed message (${error instanceof Error ? error.message : String(error)})`,
          );
        }
        checkMemory();
        for (const message of batch) {
          if (message.t === 'console') {
            host.console(message.level, message.text);
          } else if (message.t === 'call') {
            dispatch(message);
          } else if (message.ok) {
            settleRun({ ok: true, value: message.result });
            return;
          } else {
            settleRun({ ok: false, error: new SandboxScriptError(message.error) });
            return;
          }
        }
      }
    };

    start().catch(error => {
      fail(
        error instanceof SandboxScriptError
          ? error
          : sandboxError(
              'INTERNAL',
              `the script sandbox failed: ${error instanceof Error ? error.message : String(error)}`,
            ),
      );
    });
  });
  // The caller races this against its watchdog; never leave it unhandled.
  result.catch(() => undefined);
  return { result, dispose };
}
