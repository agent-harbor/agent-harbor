/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:ignore byos jsdom unprobeable callx executo curren
 *
 * TPWI **M21**: the BYOS executor's browser-resident command discipline.
 *
 * # Why this suite exists beside the Rust one
 *
 * "Verdicts do not transfer" **obliges** the weaker side rather than excusing
 * it. The Rust side models `CommandSource` as a closed enum and sweeps it; that
 * is a model of a browser fact, and a model cannot tell you whether the code
 * that runs in a browser reads the fact correctly. So this suite drives the same
 * rule through jsdom's own `window.postMessage` and the runtime's own
 * `MessageChannel`, and it carries its own sweep rather than nine ad-hoc
 * assertions — which is exactly where M14's one cross-language divergence hid.
 *
 * What is real and what is not is stated inside the first test rather than
 * claimed here: jsdom implements `window.postMessage` and does NOT implement
 * `MessageChannel`, so the port half uses the runtime's. A suite that called an
 * in-process double "a real MessageChannel in jsdom" would be the
 * claim-outruns-the-code defect on its own headline.
 *
 * # Why every case is a baseline with one variable changed
 *
 * A negative control that is never contrasted is indistinguishable from a
 * handler that drops everything. So there is one baseline command that is
 * asserted ACCEPTED, each hostile case is that baseline with exactly one field
 * or one transport changed, and the baseline is re-driven afterwards to show the
 * channel was not poisoned by the refusal.
 */

import { JSDOM } from 'jsdom';
import { describe, expect, it } from 'vitest';
import {
  EXECUTOR_COMMAND_TYPES,
  EXECUTOR_DROP_REASONS,
  EXECUTOR_PROTOCOL_VERSION,
  createExecutorCommandChannel,
  executorConnectSrcIsExactly,
  isExecutorCommandType,
  type ExecutorDropReason,
  type ExecutorMessageEvent,
} from '../src/index.js';

const PLATFORM_ORIGIN = 'https://embed.agent-harbor.com';
const GRANT_ID = 'grant-21';
const EPOCH = 9;

/**
 * The protocol version, as an INDEPENDENT LITERAL.
 *
 * # Why this is not `EXECUTOR_PROTOCOL_VERSION`
 *
 * The first draft of this suite built every envelope from the exported constant,
 * so changing the constant changed the subject *and* the expectation together
 * and the version check became unprobeable. The census PREFLIGHT found it:
 * setting `EXECUTOR_PROTOCOL_VERSION = 9999` left the whole suite GREEN, which
 * is the standard's axis-3 shape — "a constant the test loops over itself, so
 * shrinking the constant shrinks the loop". Without a preflight that requires
 * the runner to *prove it can fail*, that would have produced eight fabricated
 * SURVIVED rows.
 *
 * The fix is the one the standard names: an independent literal transcription,
 * with the comparison to the exported constant asserted once and explicitly.
 */
const PROTOCOL_VERSION_LITERAL = 1;

/**
 * Wait until `ready` holds, up to a bounded number of event-loop turns.
 *
 * A single `setTimeout(0)` is not enough: a real port delivers through the
 * runtime's own queue, which is not the timer queue, so "one tick" is a
 * guess about an implementation rather than a property of the transport. A
 * bounded poll asserts what the test actually means -- the message arrives --
 * without asserting how many turns it takes.
 */
async function settle(ready: () => boolean, turns = 50): Promise<void> {
  for (let turn = 0; turn < turns; turn += 1) {
    if (ready()) {
      return;
    }
    await new Promise(resolve => setTimeout(resolve, 1));
  }
}

/** A fresh, non-literal command id, so no two cases share one. */
let counter = 0;
function commandId(): string {
  counter += 1;
  return `cmd-${counter}-${Math.random().toString(36).slice(2)}`;
}

function baselineEnvelope(): Record<string, unknown> {
  return {
    protocol_version: PROTOCOL_VERSION_LITERAL,
    type: 'ah.executor.provider_call',
    command_id: commandId(),
    grant_id: GRANT_ID,
    epoch: EPOCH,
    payload: { model: 'claude-opus-5' },
  };
}

describe('the BYOS executor command channel', () => {
  it('accepts only the bound session port, through a REAL port and a REAL window.postMessage', async () => {
    // # What is real here and what is not
    //
    // * `window.postMessage` is **jsdom's own** implementation, so the host-page
    //   case below is a real event with a real `origin` and `source`, not a
    //   synthesized object.
    // * The session port is the **runtime's own** `MessageChannel` — jsdom does
    //   not implement one (`window.MessageChannel is not a constructor`), and
    //   saying "a real MessageChannel in jsdom" would therefore have been
    //   false. The runtime's ports deliver asynchronously through the event
    //   loop, which is the property that matters: the executor is handed a port
    //   object and messages arrive on it later, exactly as in a browser.
    //
    // The distinction is worth stating rather than glossing: the bound-port
    // check is an **object identity** comparison, and object identity is the
    // one thing that behaves identically in both implementations.
    // The document's own URL is left at jsdom's default, and that is the
    // interesting part rather than a shortcut: the port-identity check fires
    // FIRST, so the executor refuses a host-page message without consulting
    // what frame it is in or what origin the document has. A channel that
    // needed to know would be a channel an attacker who controls the framing
    // could reason about.
    const dom = new JSDOM('<!doctype html><html><body></body></html>');
    const { window } = dom;

    const channelConstructor = (globalThis as { MessageChannel?: typeof MessageChannel })
      .MessageChannel;
    expect(
      channelConstructor,
      'the runtime must provide a real MessageChannel, or the port half of this test is a double',
    ).toBeTypeOf('function');
    const channel = new channelConstructor!();
    const sessionPort = channel.port2;

    const executor = createExecutorCommandChannel({
      sessionPort,
      platformOrigin: PLATFORM_ORIGIN,
      grantId: GRANT_ID,
      epoch: EPOCH,
    });

    const deliveries: unknown[] = [];
    sessionPort.onmessage = (event: MessageEvent) => {
      // A port message has **no origin** per the HTML standard, so the platform
      // stamps the origin it established the channel with. Modelling it any
      // other way would be a check that can never fire — the
      // constant-masquerading-as-a-fact shape.
      deliveries.push(
        executor.deliver({
          data: event.data,
          origin: PLATFORM_ORIGIN,
          currentTarget: sessionPort,
        }),
      );
    };
    sessionPort.start?.();

    // The BASELINE, over the real port. Asynchronous: the assertion below is
    // only reachable if the port really delivered through the event loop.
    const baseline = baselineEnvelope();
    channel.port1.postMessage(baseline);
    expect(deliveries, 'a real port does not deliver synchronously').toHaveLength(0);
    await settle(() => deliveries.length >= 1);

    expect(deliveries).toHaveLength(1);
    expect(deliveries[0]).toMatchObject({ accepted: true });
    expect(executor.accepted()).toBe(1);

    // A REAL `window.postMessage` from the host page. It does not arrive on the
    // bound port at all, which is the point: the executor's channel is an
    // object identity rather than an origin string, so a page that can forge an
    // origin still has no reference to the port.
    let hostPageMessages = 0;
    window.addEventListener('message', (event: MessageEvent) => {
      hostPageMessages += 1;
      const delivery = executor.deliver({
        data: event.data,
        origin: event.origin,
        source: event.source,
        currentTarget: window,
      });
      expect(delivery).toEqual({ accepted: false, reason: 'not_the_session_port' });
    });
    window.postMessage({ ...baselineEnvelope(), command_id: commandId() }, '*');
    await settle(() => hostPageMessages >= 1);
    expect(hostPageMessages, 'jsdom must have delivered the window message').toBe(1);
    expect(executor.accepted()).toBe(1);
    expect(executor.drops().not_the_session_port).toBe(1);

    // ...and the baseline still works on the real port afterwards, so the drop
    // was about the transport rather than about the channel being poisoned.
    channel.port1.postMessage({ ...baselineEnvelope(), command_id: commandId() });
    await settle(() => executor.accepted() >= 2);
    expect(executor.accepted()).toBe(2);

    channel.port1.close();
    sessionPort.close();
    dom.window.close();
  });

  it('refuses every hostile variant, each by its own reason', () => {
    const sessionPort = {};
    const boundPeer = {};
    const executor = createExecutorCommandChannel({
      sessionPort,
      platformOrigin: PLATFORM_ORIGIN,
      boundPeer,
      grantId: GRANT_ID,
      epoch: EPOCH,
    });

    const honest = (data: unknown): ExecutorMessageEvent => ({
      data,
      origin: PLATFORM_ORIGIN,
      source: boundPeer,
      currentTarget: sessionPort,
    });

    // The POSITIVE CONTROL first, so every refusal below is attributable.
    expect(executor.deliver(honest(baselineEnvelope()))).toMatchObject({ accepted: true });

    const cases: Array<{ label: string; event: ExecutorMessageEvent; reason: ExecutorDropReason }> =
      [
        {
          label: 'a window, not the port',
          event: { ...honest(baselineEnvelope()), currentTarget: {} },
          reason: 'not_the_session_port',
        },
        // The four identity shapes against the platform origin: extension with
        // and without a label boundary, prefix, and the empty string. An
        // unrelated value cannot distinguish `===` from `startsWith`.
        {
          label: 'origin extended past a label boundary',
          event: { ...honest(baselineEnvelope()), origin: `${PLATFORM_ORIGIN}.evil.test` },
          reason: 'origin_not_the_platform',
        },
        {
          label: 'origin extended without a label boundary',
          event: { ...honest(baselineEnvelope()), origin: `${PLATFORM_ORIGIN}evil.test` },
          reason: 'origin_not_the_platform',
        },
        {
          label: 'origin is a prefix of the platform origin',
          event: { ...honest(baselineEnvelope()), origin: PLATFORM_ORIGIN.slice(0, -4) },
          reason: 'origin_not_the_platform',
        },
        {
          label: 'origin is empty',
          event: { ...honest(baselineEnvelope()), origin: '' },
          reason: 'origin_not_the_platform',
        },
        {
          label: 'origin differs only in case',
          event: { ...honest(baselineEnvelope()), origin: PLATFORM_ORIGIN.toUpperCase() },
          reason: 'origin_not_the_platform',
        },
        {
          label: 'another source on the bound port',
          event: { ...honest(baselineEnvelope()), source: {} },
          reason: 'source_not_the_bound_peer',
        },
        {
          label: 'a string, not an envelope',
          event: honest('ah.executor.provider_call'),
          reason: 'malformed_envelope',
        },
        {
          label: 'an array, which is an object in JS',
          event: honest([baselineEnvelope()]),
          reason: 'malformed_envelope',
        },
        { label: 'null', event: honest(null), reason: 'malformed_envelope' },
        {
          label: 'a wrong protocol version',
          event: honest({
            ...baselineEnvelope(),
            protocol_version: PROTOCOL_VERSION_LITERAL + 1,
          }),
          reason: 'protocol_version_mismatch',
        },
        {
          label: 'a type outside the allowlist',
          event: honest({ ...baselineEnvelope(), type: 'ah.executor.exfiltrate' }),
          reason: 'type_not_allowed',
        },
        {
          label: 'a type that EXTENDS an allowed one',
          event: honest({ ...baselineEnvelope(), type: 'ah.executor.provider_call.extra' }),
          reason: 'type_not_allowed',
        },
        {
          label: 'a type that is a PREFIX of an allowed one',
          event: honest({ ...baselineEnvelope(), type: 'ah.executor.provider_cal' }),
          reason: 'type_not_allowed',
        },
        {
          label: 'another grant',
          event: honest({ ...baselineEnvelope(), grant_id: 'grant-22' }),
          reason: 'malformed_envelope',
        },
        {
          label: 'a stale epoch',
          event: honest({ ...baselineEnvelope(), epoch: EPOCH - 1 }),
          reason: 'malformed_envelope',
        },
        {
          label: 'an empty command id',
          event: honest({ ...baselineEnvelope(), command_id: '' }),
          reason: 'malformed_envelope',
        },
      ];

    for (const testCase of cases) {
      expect(executor.deliver(testCase.event), testCase.label).toEqual({
        accepted: false,
        reason: testCase.reason,
      });
      // The baseline still works, so the refusal was about the one variable.
      expect(
        executor.deliver(honest(baselineEnvelope())),
        `${testCase.label} (control)`,
      ).toMatchObject({ accepted: true });
    }

    // The replay check is LAST, so no earlier refusal burns an id. A hostile
    // page that could make the platform's next legitimate `command_id` invalid
    // by guessing it would have a denial of service against the one party
    // entitled to the session.
    const replayable = baselineEnvelope();
    expect(executor.deliver({ ...honest(replayable), origin: 'https://evil.test' })).toEqual({
      accepted: false,
      reason: 'origin_not_the_platform',
    });
    expect(executor.deliver(honest(replayable))).toMatchObject({ accepted: true });
    expect(executor.deliver(honest(replayable))).toEqual({
      accepted: false,
      reason: 'command_replayed',
    });

    // Every drop reason in the closed set was exercised by something, except
    // the two the sweep above cannot reach on this transport. Stated rather
    // than left as an implicit gap.
    const drops = executor.drops();
    const unexercised = EXECUTOR_DROP_REASONS.filter(reason => drops[reason] === 0);
    expect(unexercised, 'every drop reason must be reachable').toEqual([]);
  });

  it('the exported protocol version is the one this suite transcribes', () => {
    // The one place the exported constant and the independent literal meet. If
    // the constant moves, THIS fails -- rather than every envelope quietly
    // moving with it and the version check becoming undetectable.
    expect(EXECUTOR_PROTOCOL_VERSION).toBe(PROTOCOL_VERSION_LITERAL);
  });

  it('the type allowlist is exact and closed', () => {
    expect(EXECUTOR_COMMAND_TYPES).toHaveLength(3);
    for (const type of EXECUTOR_COMMAND_TYPES) {
      expect(isExecutorCommandType(type)).toBe(true);
    }
    for (const rejected of [
      '',
      'ah.executor',
      'ah.executor.provider_call ',
      ' ah.executor.provider_call',
      'AH.EXECUTOR.PROVIDER_CALL',
      'ah.executor.provider_callx',
      undefined,
      null,
      42,
      {},
    ]) {
      expect(isExecutorCommandType(rejected), String(rejected)).toBe(false);
    }
    // Distinct, so a drop is attributable.
    expect(new Set(EXECUTOR_COMMAND_TYPES).size).toBe(EXECUTOR_COMMAND_TYPES.length);
  });

  it('the connect-src statement is a SET equality in both directions', () => {
    const expected = [PLATFORM_ORIGIN, 'https://api.anthropic.com'];
    expect(executorConnectSrcIsExactly([...expected].reverse(), expected)).toBe(true);
    // One too many is the exfiltration path.
    expect(executorConnectSrcIsExactly([...expected, 'https://evil.test'], expected)).toBe(false);
    // One missing is a broken executor. A superset test would catch only this.
    expect(executorConnectSrcIsExactly([PLATFORM_ORIGIN], expected)).toBe(false);
    // The empty policy, and the empty expectation.
    expect(executorConnectSrcIsExactly([], expected)).toBe(false);
    expect(executorConnectSrcIsExactly(expected, [])).toBe(false);
    expect(executorConnectSrcIsExactly([], [])).toBe(true);
    // A duplicate is not a free pass: two copies of the broker are not the
    // broker plus a provider.
    expect(executorConnectSrcIsExactly([PLATFORM_ORIGIN, PLATFORM_ORIGIN], expected)).toBe(false);
  });
});
