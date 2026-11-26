/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The staged agent-call demo's page client (VUC-D1.6).
 *
 * Speaks the call server's page protocol (PoC/voice-mode/conductor/
 * call_server.py: JSON text messages, binary audio) and owns the
 * browser's side of the call:
 *
 * - While a call rings, nothing is captured: there is no MediaStream until
 *   Answer (Voice-Channel.md, "WebUI And Desktop Voice Surfaces": "while it
 *   rings, nothing is captured"). Decline, Later and "Text me instead" never
 *   open the microphone.
 * - Answer opens the microphone (getUserMedia, in the click's user
 *   activation, with echo cancellation, since the talker's voice plays while
 *   it is open), then tells the server. A refused microphone declines the
 *   call rather than answering it mute.
 * - During the call the microphone streams as 20 ms frames of 16 kHz PCM16,
 *   and the talker's 24 kHz PCM16 is played as it arrives.
 * - Whatever ends the call (the server's end, Hang up, a lost connection),
 *   every track stops and the player stops.
 *
 * The browser pieces (WebSocket, capture, player, ring tone) are injected, so
 * the tests run it without a microphone or a speaker.
 */

import {
  startBrowserVoiceCapture,
  type VoiceCaptureController,
  type VoiceCaptureStartOptions,
} from './audio-capture';
import { CALL_OUT_RATE, Pcm16Downsampler, StreamingPcmPlayer } from './pcm-stream';

export type CallDemoKind = 'urgent' | 'call_request';
export type CallDemoTalker = 'minicpm' | 'cascade';
export type CallDemoPhase = 'connecting' | 'idle' | 'ringing' | 'answering' | 'in-call' | 'ended';

export interface CallDemoRing {
  call_id: string;
  kind: CallDemoKind;
  talker: CallDemoTalker;
  title: string;
  situation: string;
  why_now?: string;
  questions: { question: string; options: string[]; recommendation: string; reason?: string }[];
  brief: string;
}

/** Every message the server sends, plus the client's own error and end. */
/**
 * The thinking assistant's activity on one turn: asked (with what the user
 * said), then its outcome: a finding, nothing to add, a finding dropped as
 * superseded, or a failed request. `secs` is how long it took.
 */
export interface CallDemoBrainActivity {
  turn: number;
  state: 'asked' | 'finding' | 'nothing' | 'dropped' | 'failed';
  question?: string;
  text?: string;
  secs?: number;
  status?: string;
}

export type CallDemoEvent =
  | { type: 'hello'; kinds: CallDemoKind[]; pages?: number }
  | { type: 'pages'; count: number }
  | ({ type: 'ring' } & CallDemoRing)
  | { type: 'ring_ended'; call_id: string; outcome: string }
  | { type: 'state'; state: string }
  | {
      type: 'transcript';
      role: 'user' | 'assistant';
      turn: number;
      text: string;
      kind?: string;
      interrupted?: boolean;
    }
  | { type: 'finding'; turn: number; text: string }
  | ({ type: 'brain' } & CallDemoBrainActivity)
  | { type: 'timing'; turn: number; what: 'opening' | 'reply' | 'finding'; secs: number }
  | { type: 'decision'; turn: number; text: string }
  | { type: 'ended'; reason: string }
  | { type: 'error'; message: string }
  | { type: 'phase'; phase: CallDemoPhase };

export interface CallDemoSocket {
  readyState: number;
  binaryType: string;
  onopen: (() => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: (() => void) | null;
  onerror: (() => void) | null;
  send(data: string | ArrayBuffer | Uint8Array): void;
  close(): void;
}

export interface CallDemoPlayer {
  enqueue(pcm16: ArrayBuffer): void;
  stop(): void;
  close(): void;
}

export interface CallDemoRinger {
  start(): void;
  stop(): void;
}

export interface CallDemoDeps {
  openSocket(url: string): CallDemoSocket;
  startCapture(options: VoiceCaptureStartOptions): Promise<VoiceCaptureController>;
  createPlayer(): CallDemoPlayer;
  createRinger(): CallDemoRinger;
}

export interface CallDemoClientOptions {
  url: string;
  onEvent: (event: CallDemoEvent) => void;
}

export interface CallDemoClient {
  phase(): CallDemoPhase;
  ring(): CallDemoRing | null;
  stage(options: { kind: CallDemoKind; delaySeconds?: number; talker?: CallDemoTalker }): void;
  answer(): Promise<void>;
  decline(): Promise<void>;
  later(): Promise<void>;
  textMe(): Promise<void>;
  hangup(): Promise<void>;
  close(): void;
}

// A live call's microphone: the browser's echo cancellation and noise
// suppression on, one channel (the conductor has no echo cancellation of its own).
const CALL_AUDIO: MediaTrackConstraints = {
  echoCancellation: true,
  noiseSuppression: true,
  autoGainControl: true,
  channelCount: 1,
};
const OPEN = 1;

export function createCallDemoClient(
  options: CallDemoClientOptions,
  deps: CallDemoDeps = browserDeps(),
): CallDemoClient {
  let phase: CallDemoPhase = 'connecting';
  let ring: CallDemoRing | null = null;
  let capture: VoiceCaptureController | null = null;
  let player: CallDemoPlayer | null = null;
  let downsampler: Pcm16Downsampler | null = null;
  // True only while the answered call is open: the microphone's samples are sent
  // only then. Cleared first when the call ends, before the (async) stop.
  let live = false;
  const ringer = deps.createRinger();
  const socket = deps.openSocket(options.url);
  socket.binaryType = 'arraybuffer';

  const setPhase = (next: CallDemoPhase) => {
    if (next !== phase) {
      phase = next;
      options.onEvent({ type: 'phase', phase: next });
    }
  };
  const sendJson = (message: unknown) => {
    if (socket.readyState === OPEN) socket.send(JSON.stringify(message));
  };

  /** Stop the microphone and the player; safe to call more than once. */
  const release = async () => {
    live = false;
    const active = capture;
    capture = null;
    downsampler = null;
    player?.stop();
    player?.close();
    player = null;
    if (active) await active.stop();
  };

  const endCall = async (reason: string, report: boolean) => {
    ringer.stop();
    const wasInCall = phase === 'in-call' || phase === 'answering';
    ring = null;
    // The phase changes at once; the microphone's stop may take a moment, and
    // nothing it still delivers is sent (live is false from here).
    if (wasInCall || report) {
      if (report) options.onEvent({ type: 'ended', reason });
      setPhase('ended');
    }
    await release();
  };

  socket.onopen = () => setPhase('idle');
  socket.onclose = () => {
    if (phase === 'in-call' || phase === 'answering') void endCall('transport_lost', true);
    else ringer.stop();
  };
  socket.onerror = () =>
    options.onEvent({ type: 'error', message: 'the call server connection failed' });
  socket.onmessage = event => {
    if (event.data instanceof ArrayBuffer) {
      if (phase === 'in-call') player?.enqueue(event.data);
      return;
    }
    let message: CallDemoEvent;
    try {
      message = JSON.parse(String(event.data)) as CallDemoEvent;
    } catch {
      options.onEvent({
        type: 'error',
        message: 'the call server sent something that is not JSON',
      });
      return;
    }
    options.onEvent(message);
    switch (message.type) {
      case 'hello':
        setPhase('idle');
        break;
      case 'ring':
        if (phase === 'in-call') break;
        ring = message;
        ringer.start();
        setPhase('ringing');
        break;
      case 'ring_ended':
        if (ring && message.call_id === ring.call_id && phase === 'ringing') {
          ringer.stop();
          ring = null;
          setPhase('idle');
        }
        break;
      case 'ended':
        void endCall(message.reason, false);
        break;
      default:
        break;
    }
  };

  const respondToRing = async (wire: 'decline' | 'later' | 'text_me') => {
    if (phase !== 'ringing' || !ring) return;
    ringer.stop();
    sendJson({ type: wire, call_id: ring.call_id });
    ring = null;
    setPhase('idle');
  };

  return {
    phase: () => phase,
    ring: () => ring,
    stage: ({ kind, delaySeconds = 0, talker = 'minicpm' }) =>
      sendJson({ type: 'stage', kind, delay_s: delaySeconds, talker }),
    answer: async () => {
      if (phase !== 'ringing' || !ring) return;
      const answered = ring;
      ringer.stop();
      setPhase('answering');
      try {
        // Answering is the consent: the microphone opens here and nowhere else.
        capture = await deps.startCapture({
          audio: CALL_AUDIO,
          bufferSize: 1024,
          onSamples: (samples, rate) => {
            if (!live) return;
            downsampler ??= new Pcm16Downsampler(rate);
            for (const frame of downsampler.push(samples)) {
              if (socket.readyState === OPEN) socket.send(frame);
            }
          },
        });
      } catch (error) {
        options.onEvent({
          type: 'error',
          message: `the microphone could not be opened: ${String(error)}`,
        });
        sendJson({ type: 'decline', call_id: answered.call_id });
        ring = null;
        setPhase('idle');
        return;
      }
      player = deps.createPlayer();
      sendJson({ type: 'answer', call_id: answered.call_id });
      live = true;
      setPhase('in-call');
    },
    decline: () => respondToRing('decline'),
    later: () => respondToRing('later'),
    textMe: () => respondToRing('text_me'),
    hangup: async () => {
      if (phase !== 'in-call' && phase !== 'answering') return;
      sendJson({ type: 'hangup' });
      await release();
    },
    close: () => {
      void release();
      ringer.stop();
      socket.close();
    },
  };
}

/** The real browser pieces. */
export function browserDeps(): CallDemoDeps {
  return {
    openSocket: url => new WebSocket(url) as unknown as CallDemoSocket,
    startCapture: startBrowserVoiceCapture,
    createPlayer: () => {
      const context = new AudioContext({ sampleRate: CALL_OUT_RATE });
      const streaming = new StreamingPcmPlayer(context);
      return {
        enqueue: pcm => streaming.enqueue(pcm),
        stop: () => streaming.stop(),
        close: () => void context.close().catch(() => undefined),
      };
    },
    createRinger: createRingTone,
  };
}

/**
 * A ring tone made in the page (no audio asset): two short 440+480 Hz bursts
 * every 3 s, the North American ringback cadence
 * (https://en.wikipedia.org/wiki/Ringback_tone), at a modest level.
 */
export function createRingTone(): CallDemoRinger {
  let context: AudioContext | null = null;
  let timer: ReturnType<typeof setInterval> | null = null;
  const burst = () => {
    if (!context) return;
    const gain = context.createGain();
    gain.gain.value = 0.08;
    gain.connect(context.destination);
    for (const hz of [440, 480]) {
      const osc = context.createOscillator();
      osc.frequency.value = hz;
      osc.connect(gain);
      const now = context.currentTime;
      osc.start(now);
      osc.stop(now + 0.4);
      const again = context.createOscillator();
      again.frequency.value = hz;
      again.connect(gain);
      again.start(now + 0.6);
      again.stop(now + 1.0);
    }
  };
  return {
    start: () => {
      if (timer) return;
      context = new AudioContext();
      burst();
      timer = setInterval(burst, 3000);
    },
    stop: () => {
      if (timer) clearInterval(timer);
      timer = null;
      void context?.close().catch(() => undefined);
      context = null;
    },
  };
}
