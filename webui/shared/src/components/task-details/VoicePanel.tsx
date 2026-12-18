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

import { format, t } from '../../l10n';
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
import { SESSION_CARD_SURFACE } from '../task-feed/session/SessionCardView.js';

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
      return 'text-status-success';
    case 'warning':
      return 'text-status-waiting-text';
    case 'info':
      return 'text-status-active-text';
    case 'muted':
      return 'text-muted';
    case 'error':
      return 'text-status-error';
    default:
      return 'text-secondary';
  }
}

function statusBgClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-status-success/10';
    case 'warning':
      return 'bg-status-waiting/10';
    case 'info':
      return 'bg-status-active/10';
    case 'muted':
      return 'bg-surface-hover';
    case 'error':
      return 'bg-status-error/10';
    default:
      return 'bg-surface-hover';
  }
}

function speakerBgClass(speaker: VoiceSpeaker): string {
  switch (speaker) {
    case 'user':
      return 'bg-[var(--lane-1)]/5 border-[var(--lane-1)]/20';
    case 'agent':
      return 'bg-[var(--lane-7)]/5 border-[var(--lane-7)]/20';
    default:
      return 'bg-surface-hover border-bdr';
  }
}

function speakerTextClass(speaker: VoiceSpeaker): string {
  switch (speaker) {
    case 'user':
      return 'text-[var(--lane-1)]';
    case 'agent':
      return 'text-[var(--lane-7)]';
    default:
      return 'text-secondary';
  }
}

function callToneClass(tone: ReturnType<typeof buildVoiceCallStateVM>['tone']): string {
  switch (tone) {
    case 'success':
      return 'border-status-success/30 bg-status-success/10 text-status-success-text';
    case 'warning':
      return 'border-status-waiting/30 bg-status-waiting/10 text-status-waiting-text';
    case 'info':
      return 'border-status-active/30 bg-status-active/10 text-status-active-text';
    case 'error':
      return 'border-status-error/30 bg-status-error/10 text-status-error-text';
    case 'muted':
    default:
      return 'border-bdr bg-surface-hover text-secondary';
  }
}

function findingToneClass(status: AssistantFinding['status']): string {
  switch (status) {
    case 'reported':
      return 'border-status-success/20 bg-status-success/5 text-status-success-text';
    case 'running':
      return 'border-status-active/20 bg-status-active/5 text-status-active-text';
    case 'blocked':
      return 'border-status-error/20 bg-status-error/5 text-status-error-text';
    case 'queued':
    default:
      return 'border-bdr bg-surface-hover text-secondary';
  }
}

// =============================================================================
// Labels
// =============================================================================

/** A TTS engine with its status, as its option and the select's tooltip show it. */
function engineWithStatus(engine: string, status: string): string {
  return format(
    t({
      comment: 'engine: a speech synthesis engine name; status: its status, such as ready',
    })`${engine} (${status})`,
  );
}

/** A finding's status as its tag shows it (drawn in capitals); an unknown one as given. */
function findingStatusLabel(status: string): string {
  switch (status) {
    case 'queued':
      return format(t({ ctx: 'assistant finding status' })`queued`);
    case 'running':
      return format(t({ ctx: 'assistant finding status' })`running`);
    case 'reported':
      return format(t({ ctx: 'assistant finding status' })`reported`);
    case 'blocked':
      return format(t({ ctx: 'assistant finding status' })`blocked`);
    default:
      return status;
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
        <div class="absolute inset-0 animate-ping rounded-full border-2 border-status-success/30" />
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
  // The engine's full name and status, for a window narrow enough to cut it.
  const selectedEngineTitle = () => {
    const engine = ttsSelection().engineOptions.find(option => option.selected);
    return engine ? engineWithStatus(engine.label, engine.statusLabel) : undefined;
  };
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
    <section
      class="w-full space-y-3"
      data-testid="voice-panel"
      aria-label={format(t`Manager voice controls`)}
    >
      <div class={`flex items-center gap-3 rounded-lg border ${SESSION_CARD_SURFACE} p-3`}>
        <MicrophoneIcon status={connectionStatus()} />

        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-2">
            <span class={`text-sm font-medium ${statusColorClass(statusColor())}`}>
              {statusLabel()}
            </span>
          </div>
          <Show when={props.transcription}>
            <div
              class="mt-1 truncate text-xs text-primary"
              dir="auto"
              data-testid="live-transcription"
            >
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
          class={`rounded-lg border ${SESSION_CARD_SURFACE} p-3`}
          data-testid="audio-mode-controls"
        >
          <div class="mb-2 text-xs font-medium text-secondary">{format(t`Audio mode`)}</div>
          <div
            class="grid grid-cols-3 gap-2"
            role="group"
            aria-label={format(t`Audio capture mode`)}
          >
            <For each={['push-to-talk', 'hold-to-talk', 'always-on'] as const}>
              {mode => (
                <button
                  type="button"
                  class={`min-h-10 rounded-md border px-2 py-2 text-start text-xs transition-colors focus-ring ${
                    audioMode() === mode
                      ? 'border-brand-primary bg-brand-primary/10 text-primary'
                      : 'border-bdr-interactive bg-surface-input text-primary hover:border-brand-primary/50'
                  }`}
                  aria-pressed={audioMode() === mode}
                  data-testid={`audio-mode-${mode}`}
                  onClick={() => props.onAudioModeChange?.(mode)}
                >
                  <span class="block font-semibold">{getVoiceAudioModeLabel(mode)}</span>
                  <span class="block truncate text-xs text-secondary">
                    {getVoiceAudioModeDescription(mode)}
                  </span>
                </button>
              )}
            </For>
          </div>

          <Show when={audioMode() === 'always-on'}>
            <div class="mt-3 grid gap-2 sm:grid-cols-2" data-testid="leader-phrase-controls">
              <label class="text-xs text-secondary">
                {format(t({ ctx: 'the always-on leader phrase' })`Leader`)}
                <input
                  class="input mt-1 w-full px-2 text-xs"
                  data-testid="leader-phrase-input"
                  value={leaderPhrase().leaderPhrase}
                  aria-invalid={!leaderPhrase().valid}
                  onInput={event => props.onLeaderPhraseChange?.(event.currentTarget.value)}
                />
              </label>
              <label class="text-xs text-secondary">
                {format(t({ ctx: 'the always-on wake phrase' })`Wake`)}
                <input
                  class="input mt-1 w-full px-2 text-xs"
                  data-testid="wake-phrase-input"
                  value={leaderPhrase().wakePhrase}
                  aria-invalid={!leaderPhrase().valid}
                  onInput={event => props.onWakePhraseChange?.(event.currentTarget.value)}
                />
              </label>
              <Show when={!leaderPhrase().valid}>
                <div class="text-xs font-medium text-status-error-text sm:col-span-2">
                  {leaderPhrase().validationMessage}
                </div>
              </Show>
            </div>
          </Show>

          <div class="mt-3 flex flex-wrap gap-2">
            <button
              type="button"
              class="btn btn-primary"
              disabled={captureActive() || callState().canHangUp}
              data-testid="start-audio-button"
              onClick={() => props.onStartAudio?.()}
            >
              {format(t`Start call`)}
            </button>
            <button
              type="button"
              class="btn btn-secondary"
              disabled={!captureActive() && !callState().canHangUp}
              data-testid="stop-audio-button"
              onClick={() => props.onStopAudio?.()}
            >
              {format(t`Stop call`)}
            </button>
            <Show when={callState().canInterrupt || connectionStatus() === 'assistant-speaking'}>
              <button
                type="button"
                class="btn btn-secondary"
                data-testid="interrupt-playback-button"
                onClick={() => props.onInterruptPlayback?.()}
              >
                {format(t`Interrupt reply`)}
              </button>
            </Show>
          </div>
        </div>

        <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-3`} data-testid="tts-selection">
          <div class="mb-2 text-xs font-medium text-secondary">{format(t`TTS output`)}</div>
          {/* The warning on its own row, wrapping: its whole text is the remedy. */}
          <Show when={ttsSelection().degraded}>
            <p
              class="mb-2 flex items-start gap-1.5 rounded-md border border-status-warning/40 bg-status-warning/10 px-2.5 py-1.5 text-xs text-status-warning-text"
              role="status"
              data-testid="tts-degraded"
            >
              <svg
                class="mt-px h-3.5 w-3.5 flex-none"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
                stroke-linejoin="round"
                aria-hidden="true"
              >
                <path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0Z" />
                <path d="M12 9v4" />
                <path d="M12 17h.01" />
              </svg>
              <span class="min-w-0 [overflow-wrap:anywhere]">{ttsSelection().degradedReason}</span>
            </p>
          </Show>
          {/* Engine and Voice stacked: an engine's name and status fit in full. */}
          <div class="grid gap-2">
            <label class="text-xs text-secondary">
              {format(t({ ctx: 'speech synthesis engine' })`Engine`)}
              <select
                class="mt-1 w-full"
                data-testid="tts-engine-select"
                title={selectedEngineTitle()}
                value={ttsSelection().selectedEngineId ?? ''}
                onChange={event => props.onTtsEngineChange?.(event.currentTarget.value)}
              >
                <For each={ttsSelection().engineOptions}>
                  {engine => (
                    <option value={engine.id} selected={engine.selected}>
                      {engineWithStatus(engine.label, engine.statusLabel)}
                    </option>
                  )}
                </For>
              </select>
            </label>
            <label class="text-xs text-secondary">
              {format(t({ ctx: 'speech synthesis voice' })`Voice`)}
              <select
                class="mt-1 w-full"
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
              class="btn btn-secondary"
              disabled={
                props.ttsPreviewLoading ||
                !ttsSelection().selectedEngineId ||
                !ttsSelection().selectedVoiceId
              }
              data-testid="tts-preview-button"
              onClick={() => props.onPreviewTtsVoice?.()}
            >
              {props.ttsPreviewLoading ? format(t`Previewing...`) : format(t`Preview voice`)}
            </button>
            <Show when={props.ttsPreviewError}>
              <span
                class="min-w-0 text-xs font-medium text-status-error-text [overflow-wrap:anywhere]"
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
          class={`rounded-lg border ${SESSION_CARD_SURFACE} p-3`}
          data-testid="permission-prompts"
        >
          <div class="mb-2 text-xs font-medium text-secondary">{format(t`Permissions`)}</div>
          <div class="space-y-2">
            <For each={permissionPrompts()}>
              {prompt => (
                <div class="flex items-center justify-between gap-3 rounded-md border border-bdr px-3 py-1.5">
                  <span
                    class={`min-w-0 truncate text-xs ${
                      prompt.blocked
                        ? 'text-status-error-text'
                        : prompt.state === 'granted'
                          ? 'text-status-success-text'
                          : 'text-primary'
                    }`}
                    data-testid={`permission-${prompt.id}`}
                  >
                    {prompt.label}
                  </span>
                  <button
                    type="button"
                    class="btn btn-secondary"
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
          class={`rounded-lg border ${SESSION_CARD_SURFACE} p-3`}
          data-testid="screen-context-controls"
        >
          <div class="mb-2 flex items-center justify-between gap-2">
            <span class="text-xs font-medium text-secondary">{format(t`Screen context`)}</span>
            <button
              type="button"
              class="btn btn-secondary"
              disabled={screenContextMode() === 'off'}
              data-testid="stop-screen-context-button"
              onClick={() => props.onStopScreenContext?.()}
            >
              {format(t`Stop screen`)}
            </button>
          </div>
          <div class="grid grid-cols-2 gap-2">
            <For each={['off', 'metadata', 'screenshot-ocr', 'vision-summary'] as const}>
              {mode => (
                <button
                  type="button"
                  class={`rounded-md border px-2 py-1.5 text-xs focus-ring ${
                    screenContextMode() === mode
                      ? 'border-brand-primary bg-brand-primary/10 text-primary'
                      : 'border-bdr-interactive bg-surface-input text-primary hover:border-brand-primary/50'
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

      <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-3`}>
        <div class="segmented mb-3" role="tablist" aria-label={format(t`Voice conversation panes`)}>
          <button
            type="button"
            role="tab"
            aria-selected={activePane() === 'transcript'}
            class="segmented-item flex-none px-3"
            data-testid="voice-pane-transcript"
            onClick={() => setActivePane('transcript')}
          >
            {format(t`Transcript`)}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activePane() === 'assistants'}
            class="segmented-item flex-none px-3"
            data-testid="voice-pane-assistants"
            onClick={() => setActivePane('assistants')}
          >
            {format(t`Assistant findings`)}
          </button>
        </div>

        <Show when={activePane() === 'transcript'}>
          <Show
            when={hasTranscript()}
            fallback={
              <div class="text-sm text-muted" data-testid="transcript-empty">
                {format(t`No transcript yet`)}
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
                        <span class="font-mono text-[11px] text-muted">
                          {formatVoiceDuration(segment.timestamp)}
                        </span>
                      </div>
                      <div class="text-primary" dir="auto">
                        {segment.text}
                      </div>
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
                {format(t`No assistant findings yet`)}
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
                      <span class="font-mono text-[11px] text-secondary">
                        {formatVoiceDuration(finding.timestamp)}
                      </span>
                      <span class="ms-auto text-[11px] font-semibold uppercase">
                        {findingStatusLabel(finding.status)}
                      </span>
                    </div>
                    <div class="text-primary" dir="auto">
                      {finding.summary}
                    </div>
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
