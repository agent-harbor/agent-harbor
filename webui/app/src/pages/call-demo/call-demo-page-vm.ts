/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The staged agent-call page's view-model (VUC-D1.6): the staging choices
 * (urgent call or call request, the delay before it rings, which talker),
 * and everything the call server reports, as signals for the view.
 */

import { createSignal } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import type {
  CallDemoArm,
  CallDemoBrainActivity,
  CallDemoClient,
  CallDemoEvent,
  CallDemoItem,
  CallDemoKind,
  CallDemoPhase,
  CallDemoRing,
  CallDemoTalker,
  CallDemoTalkerChoice,
  CallDemoWarming,
} from '~/lib/voice/call-demo-client';
import type { CallPanelEntry, CallPanelTiming } from '~/components/call/CallPanel';

export type CallDemoClientFactory = (onEvent: (event: CallDemoEvent) => void) => CallDemoClient;

const MAX_ERRORS = 5;

export function createCallDemoPageVM(makeClient: CallDemoClientFactory) {
  const [phase, setPhase] = createSignal<CallDemoPhase>('connecting');
  const [ring, setRing] = createSignal<CallDemoRing | null>(null);
  const [callState, setCallState] = createSignal<string>('connecting');
  const [entries, setEntries] = createSignal<CallPanelEntry[]>([]);
  const [brain, setBrain] = createSignal<CallDemoBrainActivity[]>([]);
  const [timings, setTimings] = createSignal<CallPanelTiming[]>([]);
  const [decisions, setDecisions] = createSignal<{ turn: number; text: string }[]>([]);
  const [brief, setBrief] = createSignal('');
  const [endedReason, setEndedReason] = createSignal<string | undefined>(undefined);
  // The pages connected to the call server, this one included: every one rings.
  const [pagesOpen, setPagesOpen] = createSignal(1);
  const [warming, setWarming] = createSignal<CallDemoWarming | null>(null);
  const [errors, setErrors] = createSignal<string[]>([]);
  const [talkerInCall, setTalkerInCall] = createSignal<CallDemoTalker>('cascade');
  const [kind, setKind] = createSignal<CallDemoKind>('urgent');
  // The cascade is the default; MiniCPM-o is for experiments only (the operator
  // after window 4b, 2026-11-28).
  const [talker, setTalker] = createSignal<CallDemoTalker>('cascade');
  // The talkers the server offers (its hello); the built-in two until it says.
  const [talkers, setTalkers] = createSignal<CallDemoTalkerChoice[]>([
    { id: 'cascade', label: format(t`Cascaded (Whisper → Qwen → Kokoro)`) },
    { id: 'minicpm', label: format(t`MiniCPM-o speech-to-speech (experimental)`) },
  ]);
  const [talkerLabel, setTalkerLabel] = createSignal('');
  const [delay, setDelay] = createSignal(0);
  // An inbox call (a server started with --brief-dirs): how many briefs it goes
  // through, the arm chosen for the next call, and the item being discussed.
  const [itemsAvailable, setItemsAvailable] = createSignal(0);
  const [arm, setArm] = createSignal<CallDemoArm>('reset');
  const [item, setItem] = createSignal<CallDemoItem | null>(null);

  const onEvent = (event: CallDemoEvent) => {
    switch (event.type) {
      case 'hello':
        if (event.pages) setPagesOpen(event.pages);
        setItemsAvailable(event.items ?? 0);
        if (event.talkers?.length) setTalkers(event.talkers);
        break;
      case 'item': {
        const { type: _type, brief: itemBrief, ...current } = event;
        setItem(current);
        if (itemBrief) setBrief(itemBrief);
        // A reset item counts its turns from 1 again: its assistant's rows start afresh.
        setBrain([]);
        break;
      }
      case 'pages':
        setPagesOpen(event.count);
        break;
      case 'warming': {
        const { type: _type, ...state } = event;
        setWarming(state);
        break;
      }
      case 'phase':
        setPhase(event.phase);
        break;
      case 'ring':
        // A new call: a clean view.
        setRing(event);
        setBrief(event.brief);
        setTalkerInCall(event.talker);
        setTalkerLabel(
          event.talker_label ??
            talkers().find(choice => choice.id === event.talker)?.label ??
            event.talker,
        );
        setEntries([]);
        setBrain([]);
        setItem(null);
        setTimings([]);
        setDecisions([]);
        setEndedReason(undefined);
        setCallState('connecting');
        break;
      case 'state':
        setCallState(event.state);
        break;
      case 'transcript':
        setEntries(list => [
          ...list,
          {
            type: 'transcript',
            role: event.role,
            turn: event.turn,
            text: event.text,
            interrupted: event.interrupted ?? false,
          },
        ]);
        break;
      case 'finding':
        setEntries(list => [...list, { type: 'finding', turn: event.turn, text: event.text }]);
        break;
      case 'brain': {
        // One row per turn: the outcome replaces "asked" and keeps its question.
        const { type: _type, ...activity } = event;
        setBrain(list => {
          const at = list.findIndex(a => a.turn === activity.turn);
          if (at < 0) return [...list, activity];
          const merged = { ...list[at]!, ...activity };
          return [...list.slice(0, at), merged, ...list.slice(at + 1)];
        });
        break;
      }
      case 'timing':
        setTimings(list => [...list, { turn: event.turn, what: event.what, secs: event.secs }]);
        break;
      case 'decision':
        setDecisions(list => [...list, { turn: event.turn, text: event.text }]);
        break;
      case 'ended':
        setEndedReason(event.reason);
        setCallState('ended');
        break;
      case 'error':
        setErrors(list => [...list, event.message].slice(-MAX_ERRORS));
        break;
      default:
        break;
    }
  };

  const client = makeClient(onEvent);

  return {
    phase,
    ring,
    callState,
    entries,
    brain,
    timings,
    decisions,
    brief,
    endedReason,
    errors,
    pagesOpen,
    warming,
    talkerInCall,
    kind,
    setKind,
    talker,
    setTalker,
    talkers,
    talkerLabel,
    delay,
    setDelay,
    itemsAvailable,
    arm,
    setArm,
    item,
    stage: () =>
      client.stage({
        kind: kind(),
        delaySeconds: delay(),
        talker: talker(),
        ...(itemsAvailable() > 0 ? { arm: arm() } : {}),
      }),
    answer: () => client.answer(),
    decline: () => client.decline(),
    later: () => client.later(),
    textMe: () => client.textMe(),
    hangup: () => client.hangup(),
    dispose: () => client.close(),
  };
}

export type CallDemoPageVM = ReturnType<typeof createCallDemoPageVM>;

/**
 * The call server's WebSocket: the page's own origin (on m1-mini the call
 * server serves this page itself), or `?server=` when it is a ws:// or wss://
 * URL; anything else is ignored.
 */
export function callDemoServerUrl(location: {
  protocol: string;
  host: string;
  search: string;
}): string {
  const override = new URLSearchParams(location.search).get('server');
  if (override && /^wss?:\/\//.test(override)) return override;
  return `${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/call-demo/ws`;
}

/**
 * Labs pages exist in development builds and in a build made with
 * VITE_AH_LABS=1 (the staged demo's bundle); never in the hub's WebUI, whose
 * Labs area is decided with D2 (gap G3).
 */
export function labsEnabled(env: { DEV?: boolean; VITE_AH_LABS?: string }): boolean {
  return Boolean(env.DEV) || env.VITE_AH_LABS === '1';
}
