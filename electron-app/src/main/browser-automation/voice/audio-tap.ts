/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Output capture mode for browser voice-dialogue backends
 * (specs/Voice-Backend-System.md, "Browser Voice Dialogue Backends").
 *
 * The tap is a script added to the browser context before any page script
 * runs (Playwright `BrowserContext.addInitScript`). It records, in the page,
 * the audio the page *renders* and the microphone audio the page *receives*,
 * each with wall-clock timestamps, and never changes what the page does with
 * either:
 *
 * - **Microphone (input).** `MediaDevices.getUserMedia()` is wrapped: the
 *   page gets its stream unchanged, and the tap also feeds the stream's audio
 *   into its own recorder. That records when the device opened, its label (a
 *   fake device says "Fake ..."), and when the fed speech arrived.
 * - **Web Audio output.** `AudioNode.prototype.connect` is wrapped: when a
 *   page node connects to its context's `AudioDestinationNode` (the speakers),
 *   the same node is also connected to a `MediaStreamAudioDestinationNode` of
 *   that context, whose stream feeds the recorder. `disconnect` is mirrored,
 *   so a node the page stops playing stops being recorded.
 * - **Media elements.** A playing `<audio>`/`<video>` (the usual sink of a
 *   WebRTC voice reply, `srcObject` = the remote stream) is recorded from its
 *   `srcObject` audio tracks, or from `captureStream()` for a `src` URL. An
 *   element the page has routed into Web Audio
 *   (`createMediaElementSource`) is left to the Web Audio hook, and a muted
 *   element (which the user would not hear) is not recorded.
 *
 * The recorder is one AudioContext of the tap's own with two AudioWorklet
 * recorders (input, output; every output source is mixed into the output
 * one). Each worklet posts its samples with the context frame they start at.
 * A frame's wall-clock time is `offset + frame / sampleRate`, where `offset`
 * is the smallest `(arrival time - frame end time)` seen over all messages:
 * the message latency is never negative, so the minimum converges on the
 * true offset plus the shortest delivery delay (about a millisecond). Where a
 * page's Content Security Policy refuses the worklet module (a `blob:` URL),
 * the tap falls back to a ScriptProcessorNode and says so (`recorder`), with
 * timestamps uncertain by up to one buffer.
 *
 * The recorded samples are kept at their frames, not end to end, since the
 * windows are dated by their position (`windowTime`): a message that starts
 * after the previous one ended is preceded by silence for the frames the
 * recorder did not see, and a message that overlaps the previous one loses
 * the overlapping samples (`gaps` counts both). The worklet's first message
 * is the exception: its frame reads as the context's first frame (0) even
 * when the context had been rendering for a while. Observed on m4 under load
 * (Chromium 147, Playwright's 1217): the first message arrived 0.01-0.36 s
 * after the context started, about one message before the second, and the
 * second carried the frame where the first should have ended (up to 16896
 * frames, 0.35 s, past 1280). Laid end to end, every later window was dated
 * early by that skew, up to 0.33 s; the fake microphone's speech onset, dated
 * by the source's own clock (`MediaStreamTrack.stats.totalFramesDuration`),
 * agreed with the samples only with the first message ending where the second
 * starts. So the first message is placed there, and its offset taken again.
 *
 * Nothing here reads cookies, storage, credentials or network traffic; it
 * observes only audio the page plays and the microphone it opens, which is
 * what a user hears and says (the spec's non-goals).
 *
 * The page-side code is plain ES2020 in a template string. It is not a
 * TypeScript function serialised with `toString()`, because the TypeScript
 * transpilers used here (esbuild via tsx and Playwright) may inject helper
 * calls such as `__name` that do not exist in the page.
 */

import type { BrowserContext, Frame, Page } from 'playwright';
import { AUDIBLE_RMS_INT16, AUDIBLE_WINDOW_S } from './fake-microphone.js';

/** Name of the page global the tap installs. */
export const AUDIO_TAP_GLOBAL = '__ahVoiceTap';

/** How many samples each worklet message carries (10 render quanta, ~27 ms at 48 kHz). */
const WORKLET_BATCH_FRAMES = 1280;

/** One microphone stream the page opened. */
export interface TapMicrophone {
  /** Wall-clock ms (epoch) when getUserMedia resolved. */
  openedAt: number;
  /** Labels of the stream's audio tracks ("Fake Default Audio Input" for the fake device). */
  labels: string[];
  /** `MediaTrackSettings.deviceId` of each audio track. */
  deviceIds: string[];
}

/** One output source the tap recorded (or declined to). */
export interface TapSource {
  kind: 'webaudio' | 'media-element' | 'media-element-stream';
  /** Wall-clock ms when the tap first saw it. */
  at: number;
  /** What it is: the element's src, the context's sample rate, a track label. */
  detail: string;
  /** Why it is not recorded, when it is not. */
  skipped?: string;
}

/** One recorded track (input or output), as 20 ms windows. */
export interface TapTrack {
  /** Recorder sample rate (the tap context's). */
  sampleRate: number;
  /** Wall-clock ms of the first recorded sample, or null before any arrived. */
  startedAt: number | null;
  /** RMS per 20 ms window on the int16 scale, from `startedAt`. */
  windowRms: number[];
  /** Spread of the per-message clock offsets, in ms (diagnostic). */
  clockJitterMs: number | null;
  /**
   * Breaks in the frame sequence after the first message (frames the
   * recorder missed, filled with silence, or overlapping frames, dropped).
   */
  gaps: number;
  /** The recorded samples as little-endian int16, base64; only when asked. */
  pcmBase64?: string;
}

/** What the tap has seen so far. */
export interface TapSnapshot {
  /** Wall-clock ms when the tap was installed in this document. */
  installedAt: number;
  /** Wall-clock ms when the snapshot was taken (page clock). */
  takenAt: number;
  /** 'worklet', 'script-processor', or null before the recorder exists. */
  recorder: 'worklet' | 'script-processor' | null;
  microphones: TapMicrophone[];
  /** `enumerateDevices()` as "kind:label", read when the first microphone opened. */
  devices: string[];
  sources: TapSource[];
  errors: string[];
  input: TapTrack;
  output: TapTrack;
}

/** Options for the in-page tap. */
export interface AudioTapOptions {
  /** Record the microphone stream (default true). */
  input?: boolean;
  /** Record what the page plays (default true). */
  output?: boolean;
}

/**
 * The page-side source of the tap: an IIFE taking the options object. Kept in
 * a template string (see the module comment); `${...}` here are the Node-side
 * constants, substituted once.
 */
const PAGE_SOURCE = String.raw`
(function (options) {
  'use strict';
  if (window.${AUDIO_TAP_GLOBAL}) return;
  var BATCH = ${WORKLET_BATCH_FRAMES};
  var WINDOW_S = ${AUDIBLE_WINDOW_S};
  var nowMs = function () { return performance.timeOrigin + performance.now(); };
  // Some documents lack these (MediaDevices exists only in secure contexts,
  // https or localhost); the tap then installs what it can and says so.
  var hasWebAudio = typeof AudioContext !== 'undefined' && typeof AudioNode !== 'undefined';
  var hasMediaDevices = typeof MediaDevices !== 'undefined';
  var origConnect = hasWebAudio ? AudioNode.prototype.connect : null;
  var origDisconnect = hasWebAudio ? AudioNode.prototype.disconnect : null;
  var origGetUserMedia = hasMediaDevices ? MediaDevices.prototype.getUserMedia : null;
  var origPlay = HTMLMediaElement.prototype.play;
  var origCreateMediaElementSource = hasWebAudio ? AudioContext.prototype.createMediaElementSource : null;
  var NativeAudioContext = window.AudioContext;
  var ours = new WeakSet();
  var routedElements = new WeakSet();
  var tappedElements = new WeakSet();
  var tappedTracks = new Set();
  var perContext = new WeakMap();

  function newTrack() {
    // windows: RMS per 20 ms window, kept up to date as samples arrive
    // (winSum/winN: the window being filled), so a snapshot is cheap.
    return { sampleRate: 0, firstFrame: null, nextFrame: null, offset: Infinity, maxOffset: -Infinity,
             chunks: [], gaps: 0, windows: [], winSum: 0, winN: 0, firstArrived: 0, firstPlaced: false };
  }
  var state = {
    installedAt: nowMs(), recorder: null, microphones: [], devices: [], sources: [], errors: [],
    input: newTrack(), output: newTrack(),
  };
  var cap = null; // { ctx, input, output } once created

  function note(err) {
    try { state.errors.push(String(err && err.message || err).slice(0, 300)); } catch (e) { /* ignore */ }
  }

  function noteOffset(track, arrived, endFrame) {
    var off = arrived - endFrame / track.sampleRate * 1000;
    if (off < track.offset) track.offset = off;
    if (off > track.maxOffset) track.maxOffset = off;
  }

  // Append int16 samples to the track's chunks and 20 ms windows.
  function append(track, frame, pcm) {
    var win = Math.max(1, Math.round(track.sampleRate * WINDOW_S));
    for (var i = 0; i < pcm.length; i++) {
      track.winSum += pcm[i] * pcm[i];
      if (++track.winN === win) {
        track.windows.push(Math.sqrt(track.winSum / win));
        track.winSum = 0; track.winN = 0;
      }
    }
    track.chunks.push({ frame: frame, pcm: pcm });
    track.nextFrame = frame + pcm.length;
  }

  // Rebuild the windows from the chunks (after the first chunk moved).
  function rewindow(track) {
    var chunks = track.chunks;
    track.chunks = []; track.windows = []; track.winSum = 0; track.winN = 0;
    chunks.forEach(function (c) { append(track, c.frame, c.pcm); });
  }

  function receive(track, frame, samples, sampleRate) {
    var arrived = nowMs();
    track.sampleRate = sampleRate;
    var pcm = new Int16Array(samples.length);
    for (var i = 0; i < samples.length; i++) {
      var v = Math.round(samples[i] * 32768);
      pcm[i] = v > 32767 ? 32767 : (v < -32768 ? -32768 : v);
    }
    if (track.firstFrame === null) {
      track.firstFrame = frame;
      track.firstArrived = arrived;
      noteOffset(track, arrived, frame + pcm.length);
      append(track, frame, pcm);
      return;
    }
    if (frame !== track.nextFrame && track.chunks.length === 1 && !track.firstPlaced) {
      // The first message's frame is not reliable (module comment): place it
      // to end where this one starts, and take its offset again there.
      var first = track.chunks[0];
      track.firstFrame = frame - first.pcm.length;
      first.frame = track.firstFrame;
      track.offset = Infinity; track.maxOffset = -Infinity;
      noteOffset(track, track.firstArrived, frame);
      rewindow(track);
    }
    track.firstPlaced = true;
    noteOffset(track, arrived, frame + pcm.length);
    if (frame > track.nextFrame) {
      // Frames the recorder did not see: silence, so later windows keep their time.
      track.gaps++;
      var missing = frame - track.nextFrame;
      if (missing > track.sampleRate * 60) { note('recorder skipped ' + missing + ' frames'); missing = 0; }
      if (missing) append(track, track.nextFrame, new Int16Array(missing));
    } else if (frame < track.nextFrame) {
      track.gaps++;
      pcm = pcm.subarray(Math.min(pcm.length, track.nextFrame - frame));
      frame = track.nextFrame;
      if (!pcm.length) return;
    }
    append(track, frame, pcm);
  }

  var WORKLET = 'class AhVoiceTap extends AudioWorkletProcessor {' +
    'constructor(){super();this.buf=new Float32Array(' + BATCH + ');this.n=0;this.start=0;}' +
    'process(inputs){var ch=inputs[0]&&inputs[0][0];if(this.n===0)this.start=currentFrame;' +
    'if(ch)this.buf.set(ch,this.n);else this.buf.fill(0,this.n,this.n+128);this.n+=128;' +
    'if(this.n>=' + BATCH + '){this.port.postMessage({frame:this.start,samples:this.buf.slice(0,this.n)});this.n=0;}' +
    'return true;}}registerProcessor("ah-voice-tap",AhVoiceTap);';

  function mono(node) {
    node.channelCount = 1; node.channelCountMode = 'explicit'; node.channelInterpretation = 'speakers';
    return node;
  }

  function startCapture() {
    if (cap) return cap.ready;
    var ctx = new NativeAudioContext();
    ours.add(ctx);
    var sink = ctx.createGain(); sink.gain.value = 0; ours.add(sink);
    origConnect.call(sink, ctx.destination);
    var inputMix = mono(ctx.createGain()); ours.add(inputMix);
    var outputMix = mono(ctx.createGain()); ours.add(outputMix);
    cap = { ctx: ctx, input: inputMix, output: outputMix, ready: null };
    function attach(mix, track) {
      var node;
      if (state.recorder === 'worklet') {
        node = new AudioWorkletNode(ctx, 'ah-voice-tap', { numberOfInputs: 1, numberOfOutputs: 1,
          channelCount: 1, channelCountMode: 'explicit' });
        node.port.onmessage = function (ev) { receive(track, ev.data.frame, ev.data.samples, ctx.sampleRate); };
      } else {
        node = mono(ctx.createScriptProcessor(2048, 1, 1));
        node.onaudioprocess = function (ev) {
          var data = ev.inputBuffer.getChannelData(0);
          var frame = Math.round(ev.playbackTime * ctx.sampleRate);
          receive(track, frame, new Float32Array(data), ctx.sampleRate);
        };
      }
      ours.add(node);
      origConnect.call(mix, node);
      origConnect.call(node, sink);
    }
    var url = URL.createObjectURL(new Blob([WORKLET], { type: 'application/javascript' }));
    cap.ready = ctx.audioWorklet.addModule(url).then(function () { state.recorder = 'worklet'; },
      function (err) { note('worklet refused, using ScriptProcessor: ' + err); state.recorder = 'script-processor'; })
      .then(function () {
        if (options.input !== false) attach(inputMix, state.input);
        if (options.output !== false) attach(outputMix, state.output);
        return ctx.resume();
      }).catch(note);
    return cap.ready;
  }

  function addSource(kind, detail, skipped) {
    var s = { kind: kind, at: nowMs(), detail: String(detail).slice(0, 300) };
    if (skipped) s.skipped = skipped;
    state.sources.push(s);
  }

  function feedOutput(stream, kind, detail) {
    var fresh = stream.getAudioTracks().filter(function (t) { return !tappedTracks.has(t.id); });
    if (!fresh.length) return false;
    fresh.forEach(function (t) { tappedTracks.add(t.id); });
    startCapture().then(function () {
      var src = cap.ctx.createMediaStreamSource(new MediaStream(fresh)); ours.add(src);
      origConnect.call(src, cap.output);
    }).catch(note);
    addSource(kind, detail);
    return true;
  }

  // --- Web Audio: a page node connected to its destination -----------------
  function contextTap(ctx) {
    var t = perContext.get(ctx);
    if (t) return t;
    var dest = ctx.createMediaStreamDestination(); ours.add(dest);
    t = { dest: dest };
    perContext.set(ctx, t);
    feedOutput(dest.stream, 'webaudio', 'AudioContext ' + ctx.sampleRate + ' Hz');
    return t;
  }

  if (!hasWebAudio) note('no Web Audio in this document: nothing can be recorded');
  if (!hasMediaDevices) note('no MediaDevices in this document (not a secure context)');
  if (hasWebAudio) AudioNode.prototype.connect = function (target) {
    var result = origConnect.apply(this, arguments);
    try {
      if (options.output !== false && target instanceof AudioDestinationNode && !ours.has(this) &&
          !ours.has(this.context) && !(this.context instanceof OfflineAudioContext)) {
        origConnect.call(this, contextTap(this.context).dest);
      }
    } catch (err) { note(err); }
    return result;
  };
  if (hasWebAudio) AudioNode.prototype.disconnect = function (target) {
    var result = origDisconnect.apply(this, arguments);
    try {
      if (target instanceof AudioDestinationNode && !ours.has(this)) {
        var t = perContext.get(this.context);
        if (t) origDisconnect.call(this, t.dest);
      }
    } catch (err) { /* the node was not connected to the tap */ }
    return result;
  };

  // --- Media elements ---------------------------------------------------------
  if (hasWebAudio) AudioContext.prototype.createMediaElementSource = function (el) {
    try { routedElements.add(el); } catch (err) { note(err); }
    return origCreateMediaElementSource.apply(this, arguments);
  };

  function tapElement(el) {
    try {
      if (options.output === false || tappedElements.has(el) || routedElements.has(el)) return;
      if (el.muted) { addSource('media-element', el.currentSrc || 'srcObject', 'muted by the page'); return; }
      var stream = el.srcObject;
      if (stream && typeof stream.getAudioTracks === 'function') {
        if (feedOutput(stream, 'media-element-stream', 'srcObject')) tappedElements.add(el);
        return;
      }
      var capture = el.captureStream || el.mozCaptureStream;
      if (!capture) { addSource('media-element', el.currentSrc, 'captureStream unavailable'); return; }
      var captured = capture.call(el);
      var go = function () {
        if (captured.getAudioTracks().length && feedOutput(captured, 'media-element', el.currentSrc || el.src)) {
          tappedElements.add(el);
        }
      };
      if (captured.getAudioTracks().length) go();
      else captured.addEventListener('addtrack', go, { once: true });
    } catch (err) { note(err); }
  }
  if (hasWebAudio) HTMLMediaElement.prototype.play = function () {
    tapElement(this);
    return origPlay.apply(this, arguments);
  };
  // Autoplaying elements in the document never call play().
  document.addEventListener('playing', function (ev) {
    if (ev.target instanceof HTMLMediaElement) tapElement(ev.target);
  }, true);

  // --- Microphone -----------------------------------------------------------
  if (hasMediaDevices && hasWebAudio) MediaDevices.prototype.getUserMedia = function (constraints) {
    var p = origGetUserMedia.apply(this, arguments);
    var self = this;
    if (options.input === false) return p;
    return p.then(function (stream) {
      try {
        var tracks = stream.getAudioTracks();
        if (tracks.length) {
          state.microphones.push({ openedAt: nowMs(),
            labels: tracks.map(function (t) { return t.label; }),
            deviceIds: tracks.map(function (t) { var s = t.getSettings ? t.getSettings() : {}; return String(s.deviceId || ''); }) });
          if (!state.devices.length) {
            self.enumerateDevices().then(function (ds) {
              state.devices = ds.map(function (d) { return d.kind + ':' + d.label; });
            }).catch(note);
          }
          startCapture().then(function () {
            var src = cap.ctx.createMediaStreamSource(new MediaStream(tracks)); ours.add(src);
            origConnect.call(src, cap.input);
          }).catch(note);
        }
      } catch (err) { note(err); }
      return stream;
    });
  };

  // --- Reading ----------------------------------------------------------------
  function trackView(track, withPcm) {
    var out = { sampleRate: track.sampleRate, startedAt: null, windowRms: [], clockJitterMs: null, gaps: track.gaps };
    if (track.firstFrame === null || !track.sampleRate) return out;
    out.startedAt = track.offset + track.firstFrame / track.sampleRate * 1000;
    out.clockJitterMs = track.maxOffset - track.offset;
    out.windowRms = track.windows.slice();
    if (withPcm) {
      var total = 0;
      track.chunks.forEach(function (c) { total += c.pcm.length; });
      var all = new Int16Array(total);
      var at = 0;
      track.chunks.forEach(function (c) { all.set(c.pcm, at); at += c.pcm.length; });
      var bytes = new Uint8Array(all.buffer);
      var bin = '';
      for (var j = 0; j < bytes.length; j += 0x8000) {
        bin += String.fromCharCode.apply(null, bytes.subarray(j, j + 0x8000));
      }
      out.pcmBase64 = btoa(bin);
    }
    return out;
  }

  window.${AUDIO_TAP_GLOBAL} = {
    snapshot: function (opts) {
      opts = opts || {};
      return {
        installedAt: state.installedAt, takenAt: nowMs(), recorder: state.recorder,
        microphones: state.microphones.slice(), devices: state.devices.slice(),
        sources: state.sources.slice(), errors: state.errors.slice(),
        input: trackView(state.input, !!opts.pcm), output: trackView(state.output, !!opts.pcm),
      };
    },
  };
})`;

/** The init script that installs the tap with `options`. */
export function audioTapInitScript(options: AudioTapOptions = {}): string {
  return `${PAGE_SOURCE}(${JSON.stringify(options)});`;
}

/**
 * Install the tap in every page and frame the context opens from now on.
 * Must run before the provider page is loaded: a node connected or a
 * microphone opened before the tap exists is not seen.
 */
export async function installAudioTap(
  context: BrowserContext,
  options: AudioTapOptions = {},
): Promise<void> {
  await context.addInitScript({ content: audioTapInitScript(options) });
}

/**
 * Read what the tap in `target`'s main document has recorded.
 *
 * @param withPcm also return the recorded samples (base64 int16), for writing
 *   the reply to a WAV; the windows alone are enough for timestamps
 * @throws Error when the document has no tap (installAudioTap ran too late,
 *   or the document is not one the context's init scripts reach)
 */
export async function readAudioTap(target: Page | Frame, withPcm = false): Promise<TapSnapshot> {
  const snapshot = await target.evaluate(
    ({ name, pcm }) => {
      const tap = (
        window as unknown as Record<string, { snapshot(o: unknown): unknown } | undefined>
      )[name];
      return tap ? tap.snapshot({ pcm }) : null;
    },
    { name: AUDIO_TAP_GLOBAL, pcm: withPcm },
  );
  if (!snapshot) {
    throw new Error('the audio tap is not installed in this document');
  }
  return snapshot as TapSnapshot;
}

/** Decode a track's `pcmBase64` to mono float samples. */
export function trackSamples(track: TapTrack): Float32Array {
  if (!track.pcmBase64) return new Float32Array(0);
  const bytes = Buffer.from(track.pcmBase64, 'base64');
  const out = new Float32Array(Math.floor(bytes.length / 2));
  for (let i = 0; i < out.length; i++) out[i] = bytes.readInt16LE(i * 2) / 32768;
  return out;
}

/** Wall-clock ms of the start of window `index` of `track`. */
export function windowTime(track: TapTrack, index: number): number {
  if (track.startedAt === null) throw new Error('the track has not started');
  return track.startedAt + index * AUDIBLE_WINDOW_S * 1000;
}

/**
 * Index of the first window above `thresholdRms` at or after wall-clock ms
 * `fromMs` (any time when omitted), or -1.
 */
export function firstAudibleWindow(
  track: TapTrack,
  thresholdRms = AUDIBLE_RMS_INT16,
  fromMs?: number,
): number {
  if (track.startedAt === null) return -1;
  for (let i = 0; i < track.windowRms.length; i++) {
    if (fromMs !== undefined && windowTime(track, i) < fromMs) continue;
    if (track.windowRms[i] > thresholdRms) return i;
  }
  return -1;
}

/**
 * Index of the last window above `thresholdRms` that starts before
 * wall-clock ms `beforeMs` (any window when omitted), or -1.
 */
export function lastAudibleWindow(
  track: TapTrack,
  thresholdRms = AUDIBLE_RMS_INT16,
  beforeMs?: number,
): number {
  for (let i = track.windowRms.length - 1; i >= 0; i--) {
    if (beforeMs !== undefined && windowTime(track, i) >= beforeMs) continue;
    if (track.windowRms[i] > thresholdRms) return i;
  }
  return -1;
}
