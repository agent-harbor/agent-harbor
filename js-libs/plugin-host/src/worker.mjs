// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Per-plugin worker entry. Each plugin runs in its own worker thread so its CPU
 * and crashes are contained. The worker loads the plugin module, hands it a
 * deterministic context, and relays its registrations/frames up to the host.
 *
 * X1 makes the loop **live**: after activation the worker stays alive and
 * dispatches `contribution/event`s the host forwards down to a plugin-registered
 * `onEvent` handler, which updates state and pushes new frames — the LiveView
 * round-trip. Plugin code runs only here, never in the browser.
 *
 * X5 makes it **composable**: a plugin may `provide` a service (answering
 * host-brokered `service/invoke` calls in this worker with its own secrets) and/or
 * `consume` one (asking the host broker to enumerate providers and invoke their
 * methods over a real `service/invoke` → `service/result` round-trip). All calls
 * are mediated by the host — there is no peer-to-peer channel between workers.
 *
 * Written as plain ESM JavaScript (not TypeScript) so it can be spawned directly
 * as a worker_threads entry without a TypeScript loader.
 */

import { parentPort, workerData, threadId } from 'node:worker_threads';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

/** The plugin's registered event handler, if any. */
let eventHandler;
/** The plugin's registered `service/invoke` handler, if any (provider role). */
let serviceHandler;
/** The provider's `subscribe(repo, sink)` implementation, if any (F3). */
let subscribeHandler;
/** The provider's webhook-delivery handler, if any (F3). */
let webhookHandler;
/** Pending consumer round-trips, keyed by callId / queryId. */
const pendingCalls = new Map();
const pendingQueries = new Map();
/** Pending `subscribe` round-trips (consumer), keyed by reqId (F3). */
const pendingSubscribes = new Map();
/** Pending `sessions.read` round-trips (protocol 1.3), keyed by reqId. */
const pendingSessions = new Map();
// Protocol 1.5: pending `intents.run` requests, by reqId.
const pendingIntents = new Map();
/** Pending `repositories.read` round-trips (protocol 1.7), keyed by reqId. */
const pendingRepositories = new Map();
/** Pending interest registrations (protocol 1.7), keyed by reqId. */
const pendingRegistrations = new Map();
/** Pending `repositories.compare` round-trips (protocol 1.8), keyed by reqId. */
const pendingComparisons = new Map();
/** Pending `timeseries` / `storage` requests (PF-AREQ6, PF-AREQ7), keyed by reqId. */
const pendingStore = new Map();
/** The `repositories.onChanged` handlers (protocol 1.8), in registration order. */
const changeHandlers = [];
/** Live consumer sinks, keyed by host-minted subId (F3). */
const consumerSinks = new Map();
/** Live provider unsubscribes, keyed by host-minted subId (F3). */
const providerUnsubs = new Map();
/** The plugin's `onOptionsChanged` handlers, in registration order (protocol 1.2). */
const optionsHandlers = [];
let seq = 0;

/** An empty, frozen options object: what a worker sees when the host passes none. */
const NO_OPTIONS = Object.freeze({});

async function run() {
  const { pluginDir, main, pluginId, clock, secrets, tenant, scope } = workerData;
  const ownSecrets = secrets ?? {};
  // Protocol 1.2: the host resolved this worker's options (configured value or
  // default per declared key) and froze them; the activation context exposes
  // them as `ctx.options`, replaced on every `optionsChanged`.
  let currentOptions = freezeOptions(workerData.options);

  const modUrl = pathToFileURL(join(pluginDir, main)).href;
  const mod = await import(modUrl);
  const activate = mod.activate ?? (mod.default && mod.default.activate);
  if (typeof activate !== 'function') {
    throw new Error(`plugin ${pluginId} does not export an activate(ctx) function`);
  }

  /** Send one `timeseries` / `storage` request and await the host's `storeResult`. */
  const storeRequest = message => {
    const reqId = `store${pluginId}-${seq++}`;
    return new Promise((resolve, reject) => {
      pendingStore.set(reqId, { resolve, reject });
      parentPort.postMessage({ ...message, reqId });
    });
  };

  const ctx = {
    pluginId,
    clock,
    threadId,
    // X9b-2: the tenancy tier this worker runs in. `scope === 'shared'` is the
    // ONE tenant-agnostic execution (no `tenant`); `scope === 'tenant'` is a
    // per-tenant execution bound to `tenant`. A scope-aware plugin emits its
    // shared-scope contributions in the shared execution and its tenant-scope
    // contributions per tenant; a plugin that ignores `scope` (the default,
    // pre-X9b behavior) simply runs per tenant.
    tenant,
    scope: scope ?? 'tenant',
    get options() {
      return currentOptions;
    },
    onOptionsChanged(handler) {
      if (typeof handler === 'function') optionsHandlers.push(handler);
    },
    registerPanel(panel) {
      parentPort.postMessage({ type: 'registerPanel', pluginId, panel });
      return `${pluginId}:${panel.id}`;
    },
    pushWebFrame(contributionId, html, morph = 'outer') {
      parentPort.postMessage({ type: 'webFrame', contributionId, html, morph });
    },
    pushTuiFrame(contributionId, ansi) {
      parentPort.postMessage({ type: 'tuiFrame', contributionId, ansi });
    },
    pushSlotFrame(contributionId, slot) {
      parentPort.postMessage({
        type: 'slotFrame',
        contributionId,
        location: slot.location,
        web: slot.web,
        tui: slot.tui,
        box: slot.box,
      });
    },
    upsertSlot(slotId, content) {
      parentPort.postMessage({
        type: 'slotUpsert',
        contributionId: `${pluginId}:${slotId}`,
        visible: content.visible,
        forms: content.forms,
        ...(content.action !== undefined ? { action: content.action } : {}),
        // Protocol 1.4: content addressed to one viewer.
        ...(typeof content.viewer === 'string' ? { viewer: content.viewer } : {}),
      });
    },
    onEvent(handler) {
      eventHandler = handler;
    },
    // --- X5: services & composition ---
    onServiceInvoke(handler) {
      serviceHandler = handler;
    },
    secret(name) {
      return ownSecrets[name];
    },
    // Protocol 1.3: read-only visibility of the tenant's sessions. The host
    // checks the grant (and the tier) and asks the core; a refusal rejects
    // with an Error carrying the `code`.
    sessions: Object.freeze({
      list(query) {
        const reqId = `sess${pluginId}-${seq++}`;
        const status = query && typeof query.status === 'string' ? query.status : undefined;
        return new Promise((resolve, reject) => {
          pendingSessions.set(reqId, { resolve, reject });
          parentPort.postMessage({
            type: 'sessionsQuery',
            reqId,
            query: status !== undefined ? { status } : {},
          });
        });
      },
    }),
    // Protocol 1.7: read-only repository state of the tenant. The host checks
    // the grant (and the tier) and asks the core; a refusal rejects with an
    // Error carrying the `code`.
    repositories: Object.freeze({
      query(url, query) {
        const reqId = `repo${pluginId}-${seq++}`;
        const relations = query && Array.isArray(query.relations) ? query.relations : undefined;
        // Protocol 1.8: passed as given; the host checks it.
        const branchPrefix = query ? query.branchPrefix : undefined;
        return new Promise((resolve, reject) => {
          pendingRepositories.set(reqId, { resolve, reject });
          parentPort.postMessage({
            type: 'repositoriesQuery',
            reqId,
            url,
            query: {
              ...(relations !== undefined ? { relations } : {}),
              ...(branchPrefix !== undefined ? { branchPrefix } : {}),
            },
          });
        });
      },
      // Protocol 1.8: compare a base with heads or with a prefix's branches.
      // The host checks the shape (exactly one of the two) and asks the core.
      compare(url, base, heads) {
        const reqId = `cmp${pluginId}-${seq++}`;
        const h = heads && typeof heads === 'object' ? heads : {};
        return new Promise((resolve, reject) => {
          pendingComparisons.set(reqId, { resolve, reject });
          parentPort.postMessage({
            type: 'repositoriesCompare',
            reqId,
            url,
            base,
            ...(h.heads !== undefined ? { heads: h.heads } : {}),
            ...(h.branchPrefix !== undefined ? { branchPrefix: h.branchPrefix } : {}),
          });
        });
      },
      // Protocol 1.8: the host delivers a `repositories/changed` notice for a
      // repository this plugin holds interest in, for this worker's tenant.
      onChanged(handler) {
        if (typeof handler === 'function') changeHandlers.push(handler);
      },
      registerInterest(url) {
        const reqId = `reg${pluginId}-${seq++}`;
        return new Promise((resolve, reject) => {
          pendingRegistrations.set(reqId, { resolve, reject });
          parentPort.postMessage({ type: 'repositoriesRegister', reqId, url });
        });
      },
    }),
    // Protocol 1.5: the intents layer. The core decides with this plugin's
    // Extension as the origin; a refusal rejects with an Error carrying the
    // `code` (not-granted, invalid, unavailable, refused).
    intents: Object.freeze({
      run(url, options) {
        const reqId = `intent${pluginId}-${seq++}`;
        const viewer = options && typeof options.viewer === 'string' ? options.viewer : undefined;
        return new Promise((resolve, reject) => {
          pendingIntents.set(reqId, { resolve, reject });
          parentPort.postMessage({
            type: 'intentRun',
            reqId,
            url,
            ...(viewer !== undefined ? { viewer } : {}),
          });
        });
      },
    }),
    // PF-AREQ6: the plugin's own time series, kept by the host. The host
    // checks the grant, the tier and the arguments; a refusal rejects with an
    // Error carrying the `code`.
    timeseries: Object.freeze({
      append(series, points) {
        return storeRequest({ type: 'timeseriesAppend', series, points });
      },
      query(series, query) {
        return storeRequest({ type: 'timeseriesQuery', series, query: query ?? {} });
      },
    }),
    // PF-AREQ7: the plugin's private directory, created by the host.
    storage: Object.freeze({
      dir() {
        return storeRequest({ type: 'storageDir' });
      },
    }),
    upsertInbox(contributionId, item) {
      parentPort.postMessage({ type: 'inboxUpsert', contributionId, item });
    },
    retractInbox(contributionId, itemId) {
      parentPort.postMessage({ type: 'inboxRetract', contributionId, itemId });
    },
    pushActivity(contributionId, item) {
      parentPort.postMessage({ type: 'activityItem', contributionId, item });
    },
    listProviders(iface, repo) {
      const queryId = `q${pluginId}-${seq++}`;
      return new Promise(resolve => {
        pendingQueries.set(queryId, resolve);
        parentPort.postMessage({ type: 'listProviders', queryId, interface: iface, repo });
      });
    },
    invokeService(iface, provider, method, args) {
      const callId = `c${pluginId}-${seq++}`;
      return new Promise((resolve, reject) => {
        pendingCalls.set(callId, { resolve, reject });
        parentPort.postMessage({
          type: 'serviceCall',
          callId,
          interface: iface,
          provider,
          method,
          args,
        });
      });
    },
    // --- F3: live event subscriptions ---
    onSubscribe(handler) {
      subscribeHandler = handler;
    },
    onWebhook(handler) {
      webhookHandler = handler;
    },
    subscribeService(iface, provider, repo, sink) {
      const reqId = `sub${pluginId}-${seq++}`;
      return new Promise((resolve, reject) => {
        pendingSubscribes.set(reqId, { resolve, reject, sink });
        parentPort.postMessage({ type: 'subscribe', reqId, interface: iface, provider, repo });
      });
    },
  };

  // Listen for messages the host forwards down. Registered before `ready` so no
  // message can race activation; the listener also keeps the worker thread alive.
  parentPort.on('message', msg => {
    if (!msg || typeof msg !== 'object') return;
    switch (msg.type) {
      case 'optionsChanged': {
        // Replace `ctx.options` first, so a handler (or any later read) sees the
        // new values, then tell the plugin. The worker keeps running.
        currentOptions = freezeOptions(msg.options);
        const snapshot = currentOptions;
        for (const handler of optionsHandlers) {
          Promise.resolve()
            .then(() => handler(snapshot))
            .catch(reportError);
        }
        break;
      }
      case 'event':
        if (typeof eventHandler === 'function') {
          Promise.resolve()
            .then(() => eventHandler(msg.event))
            .catch(reportError);
        }
        break;
      case 'serviceInvoke':
        // Provider role: answer a brokered service/invoke in THIS worker.
        Promise.resolve()
          .then(() => {
            if (typeof serviceHandler !== 'function') {
              throw new Error(`plugin ${pluginId} provides no service handler`);
            }
            return serviceHandler(msg.method, msg.args);
          })
          .then(value => {
            parentPort.postMessage({ type: 'serviceResult', requestId: msg.requestId, value });
          })
          .catch(err => {
            parentPort.postMessage({
              type: 'serviceResult',
              requestId: msg.requestId,
              error: String(err && err.message ? err.message : err),
            });
          });
        break;
      case 'serviceResponse': {
        // Consumer role: a brokered call resolved.
        const pending = pendingCalls.get(msg.callId);
        if (pending) {
          pendingCalls.delete(msg.callId);
          if (msg.ok) pending.resolve(msg.value);
          else {
            // Protocol 1.6: the broker or the (core) provider names why.
            const err = new Error(msg.error ?? 'service call denied');
            if (typeof msg.code === 'string') err.code = msg.code;
            pending.reject(err);
          }
        }
        break;
      }
      case 'providersList': {
        const resolve = pendingQueries.get(msg.queryId);
        if (resolve) {
          pendingQueries.delete(msg.queryId);
          resolve(msg.providers ?? []);
        }
        break;
      }
      // --- F3: live event subscriptions ---
      case 'providerSubscribe': {
        // Provider role: the host asks us to activate a subscription for `repo`.
        // Register a sink that posts each emitted event up tagged with `subId`.
        if (typeof subscribeHandler === 'function') {
          try {
            const sink = event =>
              parentPort.postMessage({ type: 'providerEvent', subId: msg.subId, event });
            const unsub = subscribeHandler(msg.repo, sink);
            providerUnsubs.set(msg.subId, typeof unsub === 'function' ? unsub : () => {});
          } catch (err) {
            reportError(err);
          }
        }
        break;
      }
      case 'providerUnsubscribe': {
        const unsub = providerUnsubs.get(msg.subId);
        if (unsub) {
          providerUnsubs.delete(msg.subId);
          try {
            unsub();
          } catch (err) {
            reportError(err);
          }
        }
        break;
      }
      case 'webhookDeliver': {
        // Provider role: normalize a verified inbound webhook + emit to sinks.
        if (typeof webhookHandler === 'function') {
          Promise.resolve()
            .then(() => webhookHandler(msg.event, msg.payload))
            .catch(reportError);
        }
        break;
      }
      case 'subscribeResponse': {
        // Consumer role: the broker answered a `subscribe`.
        const pending = pendingSubscribes.get(msg.reqId);
        if (pending) {
          pendingSubscribes.delete(msg.reqId);
          if (msg.ok && msg.subId) {
            consumerSinks.set(msg.subId, pending.sink);
            pending.resolve(() => {
              consumerSinks.delete(msg.subId);
              parentPort.postMessage({ type: 'unsubscribe', subId: msg.subId });
            });
          } else {
            pending.reject(new Error(msg.error ?? 'subscribe denied'));
          }
        }
        break;
      }
      case 'intentResult': {
        // Protocol 1.5: the host answered an `intents.run`.
        const pending = pendingIntents.get(msg.reqId);
        if (pending) {
          pendingIntents.delete(msg.reqId);
          if (msg.ok) {
            pending.resolve(undefined);
          } else {
            const err = new Error(msg.error ?? 'the intent was refused');
            err.code = msg.code ?? 'refused';
            pending.reject(err);
          }
        }
        break;
      }
      case 'repositoriesRegistered': {
        // Protocol 1.7: the host answered a `repositories.registerInterest`.
        const pending = pendingRegistrations.get(msg.reqId);
        if (pending) {
          pendingRegistrations.delete(msg.reqId);
          if (msg.ok && typeof msg.canonical === 'string') {
            pending.resolve({ canonical: msg.canonical });
          } else {
            const err = new Error(msg.error ?? 'interest registration refused');
            err.code = msg.code ?? 'failed';
            pending.reject(err);
          }
        }
        break;
      }
      case 'repositoriesCompared': {
        // Protocol 1.8: the host answered a `repositories.compare`.
        const pending = pendingComparisons.get(msg.reqId);
        if (pending) {
          pendingComparisons.delete(msg.reqId);
          if (msg.ok && msg.comparison) {
            pending.resolve(msg.comparison);
          } else {
            const err = new Error(msg.error ?? 'repositories comparison refused');
            err.code = msg.code ?? 'failed';
            pending.reject(err);
          }
        }
        break;
      }
      case 'repositoriesChanged': {
        // Protocol 1.8: a change notice, to every handler; one that throws
        // is reported and does not stop the others.
        const notice = msg.notice;
        for (const handler of changeHandlers) {
          Promise.resolve()
            .then(() => handler(notice))
            .catch(reportError);
        }
        break;
      }
      case 'repositoriesResult': {
        // Protocol 1.7: the host answered a `repositories.query`.
        const pending = pendingRepositories.get(msg.reqId);
        if (pending) {
          pendingRepositories.delete(msg.reqId);
          if (msg.ok && msg.state) {
            pending.resolve(msg.state);
          } else {
            const err = new Error(msg.error ?? 'repositories read refused');
            err.code = msg.code ?? 'failed';
            pending.reject(err);
          }
        }
        break;
      }
      case 'storeResult': {
        // PF-AREQ6 / PF-AREQ7: the host answered a `timeseries` or `storage` call.
        const pending = pendingStore.get(msg.reqId);
        if (pending) {
          pendingStore.delete(msg.reqId);
          if (msg.ok) {
            pending.resolve(msg.value);
          } else {
            const err = new Error(msg.error ?? 'store request refused');
            err.code = msg.code ?? 'failed';
            pending.reject(err);
          }
        }
        break;
      }
      case 'sessionsResult': {
        // Protocol 1.3: the host answered a `sessions.list`.
        const pending = pendingSessions.get(msg.reqId);
        if (pending) {
          pendingSessions.delete(msg.reqId);
          if (msg.ok) {
            pending.resolve(Array.isArray(msg.sessions) ? msg.sessions : []);
          } else {
            const err = new Error(msg.error ?? 'sessions read refused');
            err.code = msg.code ?? 'failed';
            pending.reject(err);
          }
        }
        break;
      }
      case 'forgeEvent': {
        // Consumer role: a live event for a bound sink.
        const sink = consumerSinks.get(msg.subId);
        if (typeof sink === 'function') {
          Promise.resolve()
            .then(() => sink(msg.event))
            .catch(reportError);
        }
        break;
      }
      default:
        break;
    }
  });

  await activate(ctx);
  parentPort.postMessage({ type: 'ready' });
}

/**
 * Freeze an options object the host passed (deeply: a `json` value is an object
 * too), or return the empty one. Structured cloning across the thread boundary
 * drops the host's freeze, so the worker applies its own.
 */
function freezeOptions(options) {
  if (!options || typeof options !== 'object') return NO_OPTIONS;
  const freeze = value => {
    if (value && typeof value === 'object' && !Object.isFrozen(value)) {
      for (const v of Object.values(value)) freeze(v);
      Object.freeze(value);
    }
    return value;
  };
  return freeze(options);
}

function reportError(err) {
  try {
    parentPort.postMessage({
      type: 'error',
      message: String(err && err.message ? err.message : err),
    });
  } catch {
    // parentPort may be gone; ignore.
  }
}

run().catch(err => {
  reportError(err);
  // A non-zero exit signals a crash the host supervisor restarts with backoff.
  process.exit(1);
});
