/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 12: Voice Panel Component
 *
 * Compact panel showing voice session status with microphone icon,
 * real-time transcription display, transcript history with speaker labels,
 * and a duration counter.
 *
 * **Architecture Pattern**: Pure view component following MVVM. All business
 * logic lives in the ViewModel (voice-vm.ts). The component only handles
 * rendering and user interaction.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Dark surface backgrounds
 * - Pulsing animation for listening state
 */

import { For, Show, type JSX } from 'solid-js';
import {
  getVoiceStatusIcon,
  getVoiceStatusLabel,
  getVoiceStatusColor,
  formatVoiceDuration,
  getSpeakerLabel,
  type VoiceStatus,
  type VoiceSpeaker,
} from '~/viewmodel/voice-vm';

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
 * Props for the VoicePanel component.
 */
export interface VoicePanelProps {
  /** Current voice session status */
  status: VoiceStatus;
  /** Current transcription text (real-time) */
  transcription?: string;
  /** Session duration in seconds */
  duration: number;
  /** Transcript history segments */
  transcript?: TranscriptSegment[];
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
      return 'bg-surface-hover border-default';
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

// =============================================================================
// Sub-components
// =============================================================================

function MicrophoneIcon(props: { status: VoiceStatus }): JSX.Element {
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
        class={`w-10 h-10 rounded-full flex items-center justify-center ${statusBgClass(getVoiceStatusColor(props.status))}`}
      >
        <Show when={iconName() === 'mic' || iconName() === 'mic-off'}>
          <svg class={`w-5 h-5 ${color()}`} fill="none" stroke="currentColor" viewBox="0 0 24 24">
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
            class={`w-5 h-5 ${color()} animate-spin`}
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <circle cx="12" cy="12" r="10" stroke-width="2" stroke-dasharray="31.4 31.4" />
          </svg>
        </Show>
        <Show when={iconName() === 'volume-2'}>
          <svg class={`w-5 h-5 ${color()}`} fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" />
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M19.07 4.93a10 10 0 010 14.14M15.54 8.46a5 5 0 010 7.07"
            />
          </svg>
        </Show>
      </div>
      {/* Pulsing ring for listening */}
      <Show when={isListening()}>
        <div class="absolute inset-0 rounded-full border-2 border-emerald-400/30 animate-ping" />
      </Show>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * Voice Panel.
 *
 * Compact panel showing:
 * - Microphone icon with status-based animation
 * - Current status label
 * - Duration counter
 * - Real-time transcription
 * - Transcript history with speaker labels
 */
export function VoicePanel(props: VoicePanelProps): JSX.Element {
  const statusLabel = () => getVoiceStatusLabel(props.status);
  const statusColor = () => getVoiceStatusColor(props.status);

  return (
    <div class="w-full" data-testid="voice-panel">
      {/* Status bar */}
      <div class="flex items-center gap-3 p-3 rounded-lg border border-default bg-surface-hover mb-3">
        <MicrophoneIcon status={props.status} />

        <div class="flex-1 min-w-0">
          <div class="flex items-center gap-2">
            <span class={`text-sm font-medium ${statusColorClass(statusColor())}`}>
              {statusLabel()}
            </span>
          </div>
          {/* Real-time transcription */}
          <Show when={props.transcription}>
            <div class="text-xs text-primary mt-1 truncate" data-testid="live-transcription">
              {props.transcription}
            </div>
          </Show>
        </div>

        {/* Duration counter */}
        <div class="text-sm font-mono text-muted flex-shrink-0" data-testid="duration">
          {formatVoiceDuration(props.duration)}
        </div>
      </div>

      {/* Transcript history */}
      <Show when={props.transcript && props.transcript.length > 0}>
        <div class="space-y-2" data-testid="transcript-history">
          <div class="text-xs font-medium text-secondary px-1">Transcript</div>
          <div class="max-h-[300px] overflow-y-auto space-y-1.5">
            <For each={props.transcript}>
              {segment => (
                <div
                  class={`p-2 rounded-lg border text-sm ${speakerBgClass(segment.speaker)}`}
                  data-testid={`transcript-segment-${segment.speaker}`}
                >
                  <div class="flex items-center gap-2 mb-1">
                    <span class={`text-xs font-medium ${speakerTextClass(segment.speaker)}`}>
                      {getSpeakerLabel(segment.speaker)}
                    </span>
                    <span class="text-[10px] text-muted font-mono">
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
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default VoicePanel;
