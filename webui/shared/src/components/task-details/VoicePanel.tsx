/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 12: Voice Panel Component
 *
 * Usable manager voice-call surface with audio-mode controls, browser
 * permission disclosure, TTS selection, call state, transcript history, and
 * background assistant findings.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import {
  buildVoiceCallStateVM,
  buildVoiceLeaderPhraseVM,
  buildVoicePermissionPrompts,
  buildVoiceTtsSelectionVM,
  formatVoiceDuration,
  getSpeakerLabel,
  getVoiceAudioModeDescription,
  getVoiceAudioModeLabel,
  getVoiceScreenContextModeLabel,
  getVoiceStatusColor,
  getVoiceStatusIcon,
  getVoiceStatusLabel,
  normalizeVoiceCallConnectionState,
  type LegacyVoiceStatus,
  type VoiceAudioMode,
  type VoiceCallConnectionState,
  type VoiceCallState,
  type VoiceLeaderPhraseConfig,
  type VoicePermissionState,
  type VoiceScreenContextMode,
  type VoiceSpeaker,
  type VoiceTtsEngine,
} from '../../viewmodel/voice-vm.js';

// =============================================================================
// Types
// =============================================================================

/**
 * A segment in the voice transcript.
 */
export interface TranscriptSegment {
  text: string;
  speaker: VoiceSpeaker;
  timestamp: number;
}

/**
 * A background assistant finding surfaced during a live voice call.
 */
export interface AssistantFinding {
  id: string;
  assistant: string;
  summary: string;
  status: 'queued' | 'running' | 'reported' | 'blocked';
  timestamp: number;
}

/**
 * Props for the VoicePanel component.
 */
export interface VoicePanelProps {
  /** Current voice session status */
  status: VoiceCallConnectionState | LegacyVoiceStatus;
  /** Current transcription text (real-time) */
  transcription?: string | undefined;
  /** Session duration in seconds */
  duration: number;
  /** Transcript history segments */
  transcript?: TranscriptSegment[];
  /** Background assistant findings from manager thinking assistants */
  assistantFindings?: AssistantFinding[];
  /** Active WebUI audio capture mode */
  audioMode?: VoiceAudioMode;
  /** Browser microphone permission status */
  microphonePermission?: VoicePermissionState;
  /** Browser screen/window context permission status */
  screenContextPermission?: VoicePermissionState;
  /** Active screen/window context capture mode */
  screenContextMode?: VoiceScreenContextMode;
  /** Persistent call state returned by the voice-call surface */
  callState?: VoiceCallState;
  /** TTS engine options */
  ttsEngines?: VoiceTtsEngine[];
  /** Selected TTS engine id */
  selectedTtsEngineId?: string | null;
  /** Selected TTS voice id */
  selectedTtsVoiceId?: string | null;
  /** Always-on leader phrase */
  leaderPhrase?: string;
  /** Always-on wake phrase suffix */
  wakePhrase?: string;
  /** Invoked when the audio mode is selected */
  onAudioModeChange?: (mode: VoiceAudioMode) => void;
  /** Invoked when microphone permission is requested */
  onRequestMicrophonePermission?: () => void;
  /** Invoked when screen context permission is requested */
  onRequestScreenContextPermission?: () => void;
  /** Invoked when screen context mode is selected */
  onScreenContextModeChange?: (mode: VoiceScreenContextMode) => void;
  /** Invoked when a persistent voice call should start */
  onStartAudio?: () => void;
  /** Invoked when the active persistent voice call should stop */
  onStopAudio?: () => void;
  /** Invoked when screen context capture should stop */
  onStopScreenContext?: () => void;
  /** Invoked when TTS playback should be interrupted */
  onInterruptPlayback?: () => void;
  /** Invoked when TTS engine changes */
  onTtsEngineChange?: (engineId: string) => void;
  /** Invoked when TTS voice changes */
  onTtsVoiceChange?: (voiceId: string) => void;
  /** Invoked when the selected TTS voice should be previewed */
  onPreviewTtsVoice?: () => void;
  /** Whether a TTS preview request/playback is in progress */
  ttsPreviewLoading?: boolean;
  /** Last TTS preview error, if any */
  ttsPreviewError?: string | null;
  /** Invoked when the always-on leader phrase changes */
  onLeaderPhraseChange?: (leaderPhrase: string) => void;
  /** Invoked when the always-on wake phrase changes */
  onWakePhraseChange?: (wakePhrase: string) => void;
}

// =============================================================================
// Color mapping helpers (View layer responsibility)
// =============================================================================

function statusColorClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'text-emerald-400';
    case 'warning':
      return 'text-amber-400';
    case 'info':
      return 'text-blue-400';
    case 'muted':
      return 'text-muted';
    case 'error':
      return 'text-rose-400';
    default:
      return 'text-secondary';
  }
}

function statusBgClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-emerald-400/10';
    case 'warning':
      return 'bg-amber-400/10';
    case 'info':
      return 'bg-blue-400/10';
    case 'muted':
      return 'bg-surface-hover';
    case 'error':
      return 'bg-rose-400/10';
    default:
      return 'bg-surface-hover';
  }
}

function speakerBgClass(speaker: VoiceSpeaker): string {
  switch (speaker) {
    case 'user':
      return 'bg-cyan-400/5 border-cyan-400/20';
    case 'agent':
      return 'bg-purple-400/5 border-purple-400/20';
    default:
      return 'bg-surface-hover border-bdr';
  }
}

function speakerTextClass(speaker: VoiceSpeaker): string {
  switch (speaker) {
    case 'user':
      return 'text-cyan-400';
    case 'agent':
      return 'text-purple-400';
    default:
      return 'text-secondary';
  }
}

function callToneClass(tone: ReturnType<typeof buildVoiceCallStateVM>['tone']): string {
  switch (tone) {
    case 'success':
      return 'border-emerald-500/30 bg-emerald-950/30 text-emerald-300';
    case 'warning':
      return 'border-amber-500/30 bg-amber-950/30 text-amber-300';
    case 'info':
      return 'border-sky-500/30 bg-sky-950/30 text-sky-300';
    case 'error':
      return 'border-rose-500/30 bg-rose-950/30 text-rose-300';
    case 'muted':
    default:
      return 'border-bdr bg-surface-hover text-secondary';
  }
}

function findingToneClass(status: AssistantFinding['status']): string {
  switch (status) {
    case 'reported':
      return 'border-emerald-500/20 bg-emerald-950/20 text-emerald-300';
    case 'running':
      return 'border-sky-500/20 bg-sky-950/20 text-sky-300';
    case 'blocked':
      return 'border-rose-500/20 bg-rose-950/20 text-rose-300';
    case 'queued':
    default:
      return 'border-bdr bg-surface-hover text-secondary';
  }
}

// =============================================================================
// Sub-components
// =============================================================================

function MicrophoneIcon(props: { status: VoiceCallConnectionState }): JSX.Element {
  const isListening = () => props.status === 'listening';
  const color = () => statusColorClass(getVoiceStatusColor(props.status));
  const iconName = () => getVoiceStatusIcon(props.status);

  return (
    <div
      class={`relative flex items-center justify-center ${isListening() ? 'animate-pulse' : ''}`}
      data-testid="mic-icon"
      data-icon={iconName()}
    >
      <div
        class={`flex h-10 w-10 items-center justify-center rounded-full ${statusBgClass(getVoiceStatusColor(props.status))}`}
      >
        <Show when={iconName() === 'mic' || iconName() === 'mic-off'}>
          <svg class={`h-5 w-5 ${color()}`} fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M19 11a7 7 0 01-7 7m0 0a7 7 0 01-7-7m7 7v4m0 0H8m4 0h4M12 15a3 3 0 003-3V5a3 3 0 00-6 0v7a3 3 0 003 3z"
            />
            <Show when={iconName() === 'mic-off'}>
              <line x1="1" y1="1" x2="23" y2="23" stroke-width="2" stroke-linecap="round" />
            </Show>
          </svg>
        </Show>
        <Show when={iconName() === 'loader'}>
          <svg
            class={`h-5 w-5 animate-spin ${color()}`}
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <circle cx="12" cy="12" r="10" stroke-width="2" stroke-dasharray="31.4 31.4" />
          </svg>
        </Show>
        <Show when={iconName() === 'volume-2'}>
          <svg class={`h-5 w-5 ${color()}`} fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" />
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M19.07 4.93a10 10 0 010 14.14M15.54 8.46a5 5 0 010 7.07"
            />
          </svg>
        </Show>
        <Show when={iconName() === 'pause-circle'}>
          <svg class={`h-5 w-5 ${color()}`} fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <circle cx="12" cy="12" r="10" stroke-width="2" />
            <path stroke-linecap="round" stroke-width="2" d="M10 9v6M14 9v6" />
          </svg>
        </Show>
        <Show when={iconName() === 'alert-triangle'}>
          <svg class={`h-5 w-5 ${color()}`} fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M10.29 3.86L1.82 18a2 2 0 001.71 3h16.94a2 2 0 001.71-3L13.71 3.86a2 2 0 00-3.42 0z"
            />
            <path stroke-linecap="round" stroke-width="2" d="M12 9v4M12 17h.01" />
          </svg>
        </Show>
      </div>
      <Show when={isListening()}>
        <div class="absolute inset-0 animate-ping rounded-full border-2 border-emerald-400/30" />
      </Show>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * Voice Panel.
 */
export function VoicePanel(props: VoicePanelProps): JSX.Element {
  const [activePane, setActivePane] = createSignal<'transcript' | 'assistants'>('transcript');
  const connectionStatus = () => normalizeVoiceCallConnectionState(props.status);
  const statusLabel = () => getVoiceStatusLabel(connectionStatus());
  const statusColor = () => getVoiceStatusColor(connectionStatus());
  const audioMode = () => props.audioMode ?? 'push-to-talk';
  const screenContextMode = () => props.screenContextMode ?? 'off';
  const microphonePermission = () => props.microphonePermission ?? 'prompt';
  const screenContextPermission = () => props.screenContextPermission ?? 'prompt';
  const captureActive = () => !['idle', 'ended', 'error'].includes(connectionStatus());
  const callState = () =>
    buildVoiceCallStateVM(
      props.callState ?? {
        callId: null,
        connectionState: connectionStatus(),
        sourceLabel: 'WebUI',
        nextSequence: 0,
        completedTurns: props.transcript?.length ?? 0,
        closed: connectionStatus() === 'idle',
      },
    );
  const ttsSelection = () =>
    buildVoiceTtsSelectionVM(
      props.ttsEngines ?? [],
      props.selectedTtsEngineId ?? null,
      props.selectedTtsVoiceId ?? null,
    );
  const permissionPrompts = () =>
    buildVoicePermissionPrompts(microphonePermission(), screenContextPermission());
  const leaderPhrase = () => {
    const config: Partial<VoiceLeaderPhraseConfig> = {};
    if (props.leaderPhrase !== undefined) {
      config.leaderPhrase = props.leaderPhrase;
    }
    if (props.wakePhrase !== undefined) {
      config.wakePhrase = props.wakePhrase;
    }
    return buildVoiceLeaderPhraseVM(config);
  };
  const hasAssistantFindings = () => (props.assistantFindings?.length ?? 0) > 0;
  const hasTranscript = () => (props.transcript?.length ?? 0) > 0;

  return (
    <section class="w-full space-y-3" data-testid="voice-panel" aria-label="Manager voice controls">
      <div class="flex items-center gap-3 rounded-lg border border-bdr bg-surface-hover p-3">
        <MicrophoneIcon status={connectionStatus()} />

        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-2">
            <span class={`text-sm font-medium ${statusColorClass(statusColor())}`}>
              {statusLabel()}
            </span>
          </div>
          <Show when={props.transcription}>
            <div class="mt-1 truncate text-xs text-primary" data-testid="live-transcription">
              {props.transcription}
            </div>
          </Show>
        </div>

        <div class="flex-shrink-0 font-mono text-sm text-muted" data-testid="duration">
          {formatVoiceDuration(props.duration)}
        </div>
      </div>

      <div
        class={`rounded-lg border px-3 py-2 text-xs ${callToneClass(callState().tone)}`}
        data-testid="voice-call-state"
      >
        <div class="flex items-center gap-2">
          <span class="font-semibold">{callState().label}</span>
          <span class="min-w-0 truncate text-current/80">{callState().detail}</span>
        </div>
      </div>

      <div class="grid gap-3 md:grid-cols-[1.2fr_1fr]">
        <div
          class="rounded-lg border border-bdr bg-surface-card p-3"
          data-testid="audio-mode-controls"
        >
          <div class="mb-2 text-xs font-medium text-secondary">Audio mode</div>
          <div class="grid grid-cols-3 gap-2" role="group" aria-label="Audio capture mode">
            <For each={['push-to-talk', 'hold-to-talk', 'always-on'] as const}>
              {mode => (
                <button
                  type="button"
                  class={`min-h-10 rounded-md border px-2 py-2 text-left text-xs transition-colors focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary ${
                    audioMode() === mode
                      ? 'border-brand-primary bg-brand-primary/10 text-primary'
                      : 'border-bdr bg-surface-hover text-secondary hover:border-brand-primary/50 hover:text-primary'
                  }`}
                  aria-pressed={audioMode() === mode}
                  data-testid={`audio-mode-${mode}`}
                  onClick={() => props.onAudioModeChange?.(mode)}
                >
                  <span class="block font-semibold">{getVoiceAudioModeLabel(mode)}</span>
                  <span class="block truncate text-[10px] opacity-75">
                    {getVoiceAudioModeDescription(mode)}
                  </span>
                </button>
              )}
            </For>
          </div>

          <Show when={audioMode() === 'always-on'}>
            <div class="mt-3 grid gap-2 sm:grid-cols-2" data-testid="leader-phrase-controls">
              <label class="text-xs text-secondary">
                Leader
                <input
                  class="mt-1 w-full rounded-md border border-bdr bg-surface-hover px-2 py-2 text-xs text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary"
                  data-testid="leader-phrase-input"
                  value={leaderPhrase().leaderPhrase}
                  aria-invalid={!leaderPhrase().valid}
                  onInput={event => props.onLeaderPhraseChange?.(event.currentTarget.value)}
                />
              </label>
              <label class="text-xs text-secondary">
                Wake
                <input
                  class="mt-1 w-full rounded-md border border-bdr bg-surface-hover px-2 py-2 text-xs text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary"
                  data-testid="wake-phrase-input"
                  value={leaderPhrase().wakePhrase}
                  aria-invalid={!leaderPhrase().valid}
                  onInput={event => props.onWakePhraseChange?.(event.currentTarget.value)}
                />
              </label>
              <Show when={!leaderPhrase().valid}>
                <div class="text-[10px] font-semibold text-rose-300 sm:col-span-2">
                  {leaderPhrase().validationMessage}
                </div>
              </Show>
            </div>
          </Show>

          <div class="mt-3 flex flex-wrap gap-2">
            <button
              type="button"
              class="rounded-md border border-brand-primary/50 bg-brand-primary/10 px-3 py-1.5 text-xs font-semibold text-primary hover:border-brand-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary disabled:cursor-not-allowed disabled:opacity-50"
              disabled={captureActive() || callState().canHangUp}
              data-testid="start-audio-button"
              onClick={() => props.onStartAudio?.()}
            >
              Start call
            </button>
            <button
              type="button"
              class="rounded-md border border-bdr bg-surface-hover px-3 py-1.5 text-xs font-semibold text-primary hover:border-rose-400/60 focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary disabled:cursor-not-allowed disabled:opacity-50"
              disabled={!captureActive() && !callState().canHangUp}
              data-testid="stop-audio-button"
              onClick={() => props.onStopAudio?.()}
            >
              Stop call
            </button>
            <Show when={callState().canInterrupt || connectionStatus() === 'assistant-speaking'}>
              <button
                type="button"
                class="rounded-md border border-sky-500/40 bg-sky-950/30 px-3 py-1.5 text-xs font-semibold text-sky-200 hover:border-sky-300 focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary"
                data-testid="interrupt-playback-button"
                onClick={() => props.onInterruptPlayback?.()}
              >
                Interrupt reply
              </button>
            </Show>
          </div>
        </div>

        <div class="rounded-lg border border-bdr bg-surface-card p-3" data-testid="tts-selection">
          <div class="mb-2 flex items-center justify-between gap-2">
            <span class="text-xs font-medium text-secondary">TTS output</span>
            <Show when={ttsSelection().degraded}>
              <span
                class="truncate text-[10px] font-semibold text-amber-300"
                data-testid="tts-degraded"
              >
                {ttsSelection().degradedReason}
              </span>
            </Show>
          </div>
          <div class="grid gap-2 sm:grid-cols-2">
            <label class="text-xs text-secondary">
              Engine
              <select
                class="mt-1 w-full rounded-md border border-bdr bg-surface-hover px-2 py-2 text-xs text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary"
                data-testid="tts-engine-select"
                value={ttsSelection().selectedEngineId ?? ''}
                onChange={event => props.onTtsEngineChange?.(event.currentTarget.value)}
              >
                <For each={ttsSelection().engineOptions}>
                  {engine => (
                    <option value={engine.id} selected={engine.selected}>
                      {engine.label} ({engine.statusLabel})
                    </option>
                  )}
                </For>
              </select>
            </label>
            <label class="text-xs text-secondary">
              Voice
              <select
                class="mt-1 w-full rounded-md border border-bdr bg-surface-hover px-2 py-2 text-xs text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary"
                data-testid="tts-voice-select"
                value={ttsSelection().selectedVoiceId ?? ''}
                onChange={event => props.onTtsVoiceChange?.(event.currentTarget.value)}
              >
                <For each={ttsSelection().voiceOptions}>
                  {voice => (
                    <option value={voice.id} selected={voice.selected}>
                      {voice.label}
                    </option>
                  )}
                </For>
              </select>
            </label>
          </div>
          <div class="mt-3 flex flex-wrap items-center gap-2">
            <button
              type="button"
              class="rounded-md border border-bdr bg-surface-hover px-3 py-1.5 text-xs font-semibold text-primary hover:border-brand-primary/50 focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary disabled:cursor-not-allowed disabled:opacity-50"
              disabled={
                props.ttsPreviewLoading ||
                !ttsSelection().selectedEngineId ||
                !ttsSelection().selectedVoiceId
              }
              data-testid="tts-preview-button"
              onClick={() => props.onPreviewTtsVoice?.()}
            >
              {props.ttsPreviewLoading ? 'Previewing...' : 'Preview voice'}
            </button>
            <Show when={props.ttsPreviewError}>
              <span
                class="min-w-0 truncate text-[10px] font-semibold text-rose-300"
                data-testid="tts-preview-error"
              >
                {props.ttsPreviewError}
              </span>
            </Show>
          </div>
        </div>
      </div>

      <div class="grid gap-3 md:grid-cols-2">
        <div
          class="rounded-lg border border-bdr bg-surface-card p-3"
          data-testid="permission-prompts"
        >
          <div class="mb-2 text-xs font-medium text-secondary">Permissions</div>
          <div class="space-y-2">
            <For each={permissionPrompts()}>
              {prompt => (
                <div class="flex items-center justify-between gap-3 rounded-md bg-surface-hover px-3 py-2">
                  <span
                    class={`min-w-0 truncate text-xs ${
                      prompt.blocked
                        ? 'text-rose-300'
                        : prompt.state === 'granted'
                          ? 'text-emerald-300'
                          : 'text-primary'
                    }`}
                    data-testid={`permission-${prompt.id}`}
                  >
                    {prompt.label}
                  </span>
                  <button
                    type="button"
                    class="rounded border border-bdr px-2 py-1 text-[11px] font-semibold text-secondary hover:border-brand-primary/50 hover:text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary disabled:opacity-50"
                    disabled={prompt.state === 'granted' || prompt.state === 'unavailable'}
                    data-testid={`permission-action-${prompt.id}`}
                    onClick={() =>
                      prompt.id === 'microphone'
                        ? props.onRequestMicrophonePermission?.()
                        : props.onRequestScreenContextPermission?.()
                    }
                  >
                    {prompt.actionLabel}
                  </button>
                </div>
              )}
            </For>
          </div>
        </div>

        <div
          class="rounded-lg border border-bdr bg-surface-card p-3"
          data-testid="screen-context-controls"
        >
          <div class="mb-2 flex items-center justify-between gap-2">
            <span class="text-xs font-medium text-secondary">Screen context</span>
            <button
              type="button"
              class="rounded border border-bdr px-2 py-1 text-[11px] font-semibold text-secondary hover:border-rose-400/60 hover:text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary disabled:opacity-50"
              disabled={screenContextMode() === 'off'}
              data-testid="stop-screen-context-button"
              onClick={() => props.onStopScreenContext?.()}
            >
              Stop screen
            </button>
          </div>
          <div class="grid grid-cols-2 gap-2">
            <For each={['off', 'metadata', 'screenshot-ocr', 'vision-summary'] as const}>
              {mode => (
                <button
                  type="button"
                  class={`rounded-md border px-2 py-1.5 text-xs focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary ${
                    screenContextMode() === mode
                      ? 'border-brand-primary bg-brand-primary/10 text-primary'
                      : 'border-bdr bg-surface-hover text-secondary'
                  }`}
                  aria-pressed={screenContextMode() === mode}
                  data-testid={`screen-context-${mode}`}
                  onClick={() => props.onScreenContextModeChange?.(mode)}
                >
                  {getVoiceScreenContextModeLabel(mode)}
                </button>
              )}
            </For>
          </div>
        </div>
      </div>

      <div class="rounded-lg border border-bdr bg-surface-card p-3">
        <div
          class="mb-3 flex gap-2 border-b border-bdr pb-2"
          role="tablist"
          aria-label="Voice conversation panes"
        >
          <button
            type="button"
            role="tab"
            aria-selected={activePane() === 'transcript'}
            class={`rounded-md px-3 py-1.5 text-xs font-semibold focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary ${
              activePane() === 'transcript' ? 'bg-surface-hover text-primary' : 'text-secondary'
            }`}
            data-testid="voice-pane-transcript"
            onClick={() => setActivePane('transcript')}
          >
            Transcript
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activePane() === 'assistants'}
            class={`rounded-md px-3 py-1.5 text-xs font-semibold focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary ${
              activePane() === 'assistants' ? 'bg-surface-hover text-primary' : 'text-secondary'
            }`}
            data-testid="voice-pane-assistants"
            onClick={() => setActivePane('assistants')}
          >
            Assistant findings
          </button>
        </div>

        <Show when={activePane() === 'transcript'}>
          <Show
            when={hasTranscript()}
            fallback={
              <div class="text-sm text-muted" data-testid="transcript-empty">
                No transcript yet
              </div>
            }
          >
            <div class="space-y-2" data-testid="transcript-history">
              <div class="max-h-[300px] space-y-1.5 overflow-y-auto">
                <For each={props.transcript}>
                  {segment => (
                    <div
                      class={`rounded-lg border p-2 text-sm ${speakerBgClass(segment.speaker)}`}
                      data-testid={`transcript-segment-${segment.speaker}`}
                    >
                      <div class="mb-1 flex items-center gap-2">
                        <span class={`text-xs font-medium ${speakerTextClass(segment.speaker)}`}>
                          {getSpeakerLabel(segment.speaker)}
                        </span>
                        <span class="font-mono text-[10px] text-muted">
                          {formatVoiceDuration(segment.timestamp)}
                        </span>
                      </div>
                      <div class="text-primary">{segment.text}</div>
                    </div>
                  )}
                </For>
              </div>
            </div>
          </Show>
        </Show>

        <Show when={activePane() === 'assistants'}>
          <Show
            when={hasAssistantFindings()}
            fallback={
              <div class="text-sm text-muted" data-testid="assistant-findings-empty">
                No assistant findings yet
              </div>
            }
          >
            <div class="space-y-2" data-testid="assistant-findings">
              <For each={props.assistantFindings}>
                {finding => (
                  <div
                    class={`rounded-lg border p-2 text-sm ${findingToneClass(finding.status)}`}
                    data-testid={`assistant-finding-${finding.id}`}
                  >
                    <div class="mb-1 flex items-center gap-2">
                      <span class="text-xs font-semibold">{finding.assistant}</span>
                      <span class="font-mono text-[10px] opacity-75">
                        {formatVoiceDuration(finding.timestamp)}
                      </span>
                      <span class="ml-auto text-[10px] font-semibold uppercase opacity-80">
                        {finding.status}
                      </span>
                    </div>
                    <div class="text-primary">{finding.summary}</div>
                  </div>
                )}
              </For>
            </div>
          </Show>
        </Show>
      </div>
    </section>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default VoicePanel;
