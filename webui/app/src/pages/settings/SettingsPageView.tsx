/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page's View: the tab row and each tab's panel (general and
 * the theme chooser, voice, keyboard, agents, active agents, Extensions and their
 * per-scope defaults, telemetry, the badge), drawn from its ViewModel. Every
 * read and write goes through the ViewModel's services
 * (`pages/settings/services.ts`): the live API in the route, the stand-ins
 * in the stories and tests.
 */

import {
  SEARCH_BOX_SHORTCUTS,
  searchShortcutKeysBothPlatforms,
} from '@agent-harbor/webui-shared/lib/search-shortcuts';
import {
  createContext,
  createEffect,
  createMemo,
  createResource,
  createSignal,
  For,
  type JSX,
  onCleanup,
  onMount,
  Show,
  useContext,
} from 'solid-js';
import { buildDisabledCard } from '@agent-harbor/rest-client';
import { format, t, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import { ThemeList } from '~/components/common/ThemeList';
import {
  motionEnabled,
  motionSetting,
  motionSpeed,
  setMotionSetting,
  setMotionSpeed,
} from '@agent-harbor/webui-shared/lib/motion';
import {
  MOTION_SETTINGS,
  MOTION_SPEEDS,
  type MotionSetting,
  type MotionSpeed,
} from '@agent-harbor/webui-shared/lib/motion-setting';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';
import {
  VoicePanel,
  type TranscriptSegment,
} from '@agent-harbor/webui-shared/components/task-details/VoicePanel';
import { TelemetryBadgeSettings } from '~/components/telemetry/TelemetryBadgeSettings';
import { TelemetryHealthSettings } from '~/components/telemetry/TelemetryHealthSettings';
import { CapabilityPolicySettings } from '~/components/settings/CapabilityPolicySettings';
import type {
  ExtensionsListResponse,
  ExtensionDefaultsResponse,
  ExtensionEnablementEntry,
  ExtensionOptionsScope,
  VoiceCallChunkResponse,
  VoiceCallEventResponse,
  UserVoicePreferences,
  VoiceCallFinalizeResponse,
  VoiceCallStartRequest,
  VoiceCallStartResponse,
  VoiceTtsBackendsResponse,
} from '~/lib/api';
import {
  VoiceCaptureUnavailableError,
  WAV_CONTENT_TYPE,
  type VoiceCaptureChunk,
  type VoiceCaptureController,
} from '~/lib/voice/audio-capture';
import type {
  VoiceAudioMode,
  VoiceCallConnectionState,
  VoiceCallState,
  VoicePermissionState,
  VoiceScreenContextMode,
  VoiceTtsEngine,
} from '@agent-harbor/webui-shared/viewmodel/voice-vm';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

import { ThisDeviceNotifications } from '../../components/settings/ThisDeviceNotifications';
import { createThisDeviceVM } from '../../lib/push/push-devices';
import { SETTINGS_TABS as TABS, type SettingsPageVM } from './settings-page-vm';
import { CallsSettings } from '../../components/settings/CallsSettings';
import { LanguageSetting } from '../../components/settings/LanguageSetting';
import type { SettingsServices } from './services';

/**
 * The motion choices' labels. The shared tables carry English labels for
 * other readers; the page names each choice by its id in the interface
 * language.
 */
const MOTION_SETTING_LABEL: Record<MotionSetting, Msg> = {
  system: t({ ctx: 'motion setting', comment: 'Motion follows the operating system' })`System`,
  on: t({ ctx: 'motion setting' })`On`,
  off: t({ ctx: 'motion setting' })`Off`,
};
const MOTION_SPEED_LABEL: Record<MotionSpeed, Msg> = {
  slow: t({ ctx: 'motion speed' })`Slow`,
  normal: t({ ctx: 'motion speed' })`Normal`,
  fast: t({ ctx: 'motion speed' })`Fast`,
};

/** A speed button's tooltip: its label and the factor it multiplies durations by. */
function motionSpeedTitle(speed: (typeof MOTION_SPEEDS)[number]): string {
  const label = format(MOTION_SPEED_LABEL[speed.id]);
  const factor = speed.factor;
  return format(
    t({
      comment: 'label: a motion speed such as Slow; factor: a duration multiplier such as 1.5',
    })`${label}: ×${factor}`,
  );
}

/** The page's services, for the panels below the View (one page, one set). */
const SettingsServicesContext = createContext<SettingsServices>();

function services(): SettingsServices {
  const value = useContext(SettingsServicesContext);
  if (!value) throw new Error('a Settings panel outside SettingsPageView and without services');
  return value;
}

const VOICE_AUDIO_MODES = ['push-to-talk', 'hold-to-talk', 'always-on'] as const;
const VOICE_SCREEN_CONTEXT_MODES = ['off', 'metadata', 'screenshot-ocr', 'vision-summary'] as const;

function isVoiceAudioMode(value: unknown): value is VoiceAudioMode {
  return typeof value === 'string' && VOICE_AUDIO_MODES.includes(value as VoiceAudioMode);
}

function isVoiceScreenContextMode(value: unknown): value is VoiceScreenContextMode {
  return (
    typeof value === 'string' &&
    VOICE_SCREEN_CONTEXT_MODES.includes(value as VoiceScreenContextMode)
  );
}

function optionalNonEmpty(value: string): string | undefined {
  const trimmed = value.trim();
  return trimmed.length > 0 ? value : undefined;
}

function voiceSourceForAudioMode(mode: VoiceAudioMode): 'alwaysOn' | 'webRtcBridge' {
  return mode === 'always-on' ? 'alwaysOn' : 'webRtcBridge';
}

function microphonePermissionFromCaptureError(error: unknown): 'denied' | 'unavailable' {
  if (error instanceof VoiceCaptureUnavailableError) {
    return 'unavailable';
  }
  if (typeof DOMException !== 'undefined' && error instanceof DOMException) {
    return error.name === 'NotAllowedError' || error.name === 'PermissionDeniedError'
      ? 'denied'
      : 'unavailable';
  }
  return 'unavailable';
}

function completedTurnsFromEvents(
  events: readonly VoiceCallEventResponse[],
  currentCompletedTurns: number,
): number {
  return events.reduce((completedTurns, event) => {
    if (event.type === 'userTurn' || event.type === 'assistantAudio') {
      return Math.max(completedTurns, event.turnIndex + 1);
    }
    if (event.type === 'ended') {
      return Math.max(completedTurns, event.completedTurns);
    }
    return completedTurns;
  }, currentCompletedTurns);
}

function fallbackTtsBackends(reason: string): VoiceTtsBackendsResponse {
  return {
    configSource: 'webui-fallback',
    defaultTtsEngineId: 'fixture-tts',
    engines: [
      {
        id: 'fixture-tts',
        label: 'Fixture TTS',
        availability: 'unavailable',
        reason,
        requiresModel: false,
        deterministic: true,
        voices: [
          {
            id: 'fixture-voice',
            label: 'Fixture Voice',
            availability: 'unavailable',
            reason,
          },
        ],
      },
    ],
  };
}

function mapTtsBackendsToVoiceEngines(response: VoiceTtsBackendsResponse): VoiceTtsEngine[] {
  return response.engines.map(engine => {
    const mapped: VoiceTtsEngine = {
      id: engine.id,
      label: engine.label,
      availability: engine.availability,
      voices: engine.voices.map(voice => ({
        id: voice.id,
        label: voice.label,
      })),
    };
    if (engine.reason) {
      mapped.reason = engine.reason;
    }
    return mapped;
  });
}

function findFallbackTtsEngine(
  engines: VoiceTtsEngine[],
  defaultTtsEngineId: string | null,
): VoiceTtsEngine | undefined {
  return (
    engines.find(engine => engine.id === defaultTtsEngineId) ??
    engines.find(engine => engine.availability === 'available') ??
    engines[0]
  );
}

function resolveTtsSelection(
  engines: VoiceTtsEngine[],
  defaultTtsEngineId: string | null,
  preferredEngineId: string | null,
  preferredVoiceId: string | null,
): { engineId: string; voiceId: string | null } | null {
  const engine =
    engines.find(engine => engine.id === preferredEngineId) ??
    findFallbackTtsEngine(engines, defaultTtsEngineId);
  if (!engine) {
    return null;
  }
  const voice = engine.voices.find(voice => voice.id === preferredVoiceId) ?? engine.voices[0];
  return {
    engineId: engine.id,
    voiceId: voice?.id ?? null,
  };
}

function resolveSavedTtsSelection(
  engines: VoiceTtsEngine[],
  defaultTtsEngineId: string | null,
  preferredEngineId: string | null,
  preferredVoiceId: string | null,
): { engineId: string; voiceId: string | null } | null {
  const preferredEngine = engines.find(engine => engine.id === preferredEngineId);
  const preferredVoice =
    preferredEngine && preferredVoiceId
      ? preferredEngine.voices.find(voice => voice.id === preferredVoiceId)
      : undefined;
  if (preferredEngine && (!preferredVoiceId || preferredVoice)) {
    return {
      engineId: preferredEngine.id,
      voiceId: preferredVoice?.id ?? preferredEngine.voices[0]?.id ?? null,
    };
  }
  return resolveTtsSelection(engines, defaultTtsEngineId, null, null);
}

export function SettingsPageView(props: { vm: SettingsPageVM }): JSX.Element {
  const activeTab = props.vm.activeTab;
  const setActiveTab = props.vm.setActiveTab;

  return (
    <SettingsServicesContext.Provider value={props.vm.services}>
      <div class="flex h-full flex-col">
        {/* The page title above its tabs, as on Arena and Leaderboard: one
            header pattern for the secondary pages in the app frame. */}
        <div class="border-b border-bdr px-gutter-page">
          <h2 class="pt-4 pb-2 text-xs font-semibold uppercase tracking-wide text-secondary">
            {format(t`Settings`)}
          </h2>
          <nav class="flex gap-1" aria-label={format(t`Settings tabs`)} role="tablist">
            <For each={TABS}>
              {tab => (
                <button
                  onClick={() => setActiveTab(tab.id)}
                  class="tab"
                  aria-selected={activeTab() === tab.id}
                  role="tab"
                >
                  {format(tab.label)}
                </button>
              )}
            </For>
          </nav>
        </div>

        <div class="flex-1 overflow-y-auto p-gutter-page">
          <Show when={activeTab() === 'general'}>
            <GeneralSettings />
          </Show>
          <Show when={activeTab() === 'voice'}>
            <VoiceSettings />
          </Show>
          <Show when={activeTab() === 'calls'}>
            <CallsSettings />
          </Show>
          <Show when={activeTab() === 'notifications'}>
            <NotificationsSettings />
          </Show>
          <Show when={activeTab() === 'keyboard'}>
            <KeyboardSettings />
          </Show>
          <Show when={activeTab() === 'agents'}>
            <AgentSettings />
          </Show>
          <Show when={activeTab() === 'active'}>
            <ActiveAgentsSettings />
          </Show>
          <Show when={activeTab() === 'extensions'}>
            <div class="space-y-10">
              <ExtensionsSettings />
              <ExtensionsDefaultEditors />
            </div>
          </Show>
          <Show when={activeTab() === 'capability-policy'}>
            <CapabilityPolicySettings />
          </Show>
          <Show when={activeTab() === 'telemetry'}>
            <TelemetryHealthSettings client={props.vm.services.telemetryHealth} />
          </Show>
          <Show when={activeTab() === 'badge'}>
            <TelemetryBadgeSettings
              client={props.vm.services.telemetryBadge}
              {...(props.vm.services.clipboard !== undefined
                ? { clipboard: props.vm.services.clipboard }
                : {})}
            />
          </Show>
        </div>
      </div>
    </SettingsServicesContext.Provider>
  );
}

/**
 * The Notifications tab (specs/Phone-PWA.md § Push): this device's Web Push,
 * loaded when the tab opens. Permission is asked only from its Turn on button.
 */
function NotificationsSettings() {
  const vm = createThisDeviceVM(services().push);
  onMount(() => void vm.load());
  return <ThisDeviceNotifications vm={vm} />;
}

function VoiceSettings() {
  const svc = services();
  const [status, setStatus] = createSignal<VoiceCallConnectionState>('idle');
  const [audioMode, setAudioMode] = createSignal<VoiceAudioMode>('push-to-talk');
  const [screenMode, setScreenMode] = createSignal<VoiceScreenContextMode>('off');
  const [ttsEngine, setTtsEngine] = createSignal<string | null>(null);
  const [ttsVoice, setTtsVoice] = createSignal<string | null>(null);
  const [leaderPhrase, setLeaderPhrase] = createSignal('Harbor');
  const [wakePhrase, setWakePhrase] = createSignal('please');
  const [micPermission, setMicPermission] = createSignal<VoicePermissionState>('prompt');
  const [screenPermission, setScreenPermission] = createSignal<'prompt' | 'granted'>('prompt');
  const [transcript, setTranscript] = createSignal<TranscriptSegment[]>([]);
  const [preferencesApplied, setPreferencesApplied] = createSignal(false);
  const [ttsPreferencesApplied, setTtsPreferencesApplied] = createSignal(false);
  const [ttsPreviewLoading, setTtsPreviewLoading] = createSignal(false);
  const [ttsPreviewError, setTtsPreviewError] = createSignal<string | null>(null);
  const [callState, setCallState] = createSignal<VoiceCallState>({
    callId: null,
    connectionState: 'idle',
    sourceLabel: format(t`WebUI settings`),
    nextSequence: 0,
    completedTurns: 0,
    closed: true,
  });
  const [userPreferences] = createResource(() => svc.api.getUserPreferences());
  const [ttsBackends] = createResource(() => svc.api.getVoiceTtsBackends());

  // A Solid resource accessor RETHROWS the fetcher's error every time it is
  // read once the fetch has rejected — see `read()` in solid-js:
  //   if (err !== undefined && !pr) throw err;
  // (https://github.com/solidjs/solid/blob/main/packages/solid/src/reactive/signal.ts)
  //
  // So `resource() ?? fallback` and `!resource() && !resource.error` never
  // reach their fallback: the read throws first and, with no ErrorBoundary
  // around this page, takes the whole render down. That made every degraded
  // path below unreachable, so the Settings page crashed outright whenever
  // /api/v1 was unreachable instead of showing its "could not be loaded"
  // state. The `.error` and `.loading` properties are plain signal reads and
  // never throw, so consult them BEFORE touching the value.
  const settledUserPreferences = () => (userPreferences.error ? undefined : userPreferences());
  const settledTtsBackends = () => (ttsBackends.error ? undefined : ttsBackends());

  let activeCaptureController: VoiceCaptureController | null = null;
  const assistantAudioPlayback = svc.voice.createPlayback();
  let nextVoiceChunkSequence = 0;
  let chunkUploadQueue: Promise<VoiceCallChunkResponse | undefined> = Promise.resolve(undefined);
  const ttsEngines = createMemo(() =>
    mapTtsBackendsToVoiceEngines(
      settledTtsBackends() ??
        fallbackTtsBackends(
          ttsBackends.error
            ? format(t`Configured voice engines could not be loaded`)
            : format(t`Loading configured voice engines`),
        ),
    ),
  );

  const persistedVoicePreferences = (updates: UserVoicePreferences = {}): UserVoicePreferences => {
    const voicePreferences: UserVoicePreferences = {
      audio_mode: audioMode(),
      screen_context_mode: screenMode(),
      always_on_enabled: audioMode() === 'always-on',
    };
    const engineId = ttsEngine();
    const voiceId = ttsVoice();
    const leader = optionalNonEmpty(leaderPhrase());
    const wake = optionalNonEmpty(wakePhrase());
    if (engineId) {
      voicePreferences.tts_engine_id = engineId;
    }
    if (voiceId) {
      voicePreferences.tts_voice_id = voiceId;
    }
    if (leader) {
      voicePreferences.leader_phrase = leader;
    }
    if (wake) {
      voicePreferences.wake_phrase = wake;
    }
    return {
      ...voicePreferences,
      ...updates,
    };
  };
  const hasSavedTtsPreferences = () => {
    const voicePreferences = settledUserPreferences()?.voice_preferences;
    return (
      voicePreferences?.tts_engine_id !== undefined || voicePreferences?.tts_voice_id !== undefined
    );
  };

  const updateVoicePreferences = (updates: UserVoicePreferences) => {
    const voicePreferences = persistedVoicePreferences(updates);
    void svc.api.updateUserPreferences({ voice_preferences: voicePreferences }).catch(() => {
      // Settings stay usable with deterministic local state even when preferences cannot be saved.
    });
  };

  const callStateFromStartResponse = (
    response: VoiceCallStartResponse,
    connectionState: VoiceCallConnectionState,
  ): VoiceCallState => {
    const state: VoiceCallState = {
      callId: response.callId,
      connectionState,
      sourceLabel: response.source,
      nextSequence: response.nextSequence,
      completedTurns: response.completedTurns,
      closed: response.closed,
    };
    if (response.terminalReason) {
      state.terminalReason = response.terminalReason;
    }
    return state;
  };

  const callStateFromFinalizeResponse = (
    response: VoiceCallFinalizeResponse,
    connectionState: VoiceCallConnectionState,
  ): VoiceCallState => {
    const state: VoiceCallState = {
      callId: response.callId,
      connectionState,
      sourceLabel: callState().sourceLabel,
      nextSequence: response.nextSequence,
      completedTurns: response.completedTurns,
      closed: response.closed,
    };
    if (response.terminalReason) {
      state.terminalReason = response.terminalReason;
    }
    return state;
  };

  const updateCallStateFromChunkResponse = (
    response: VoiceCallChunkResponse,
    connectionState: VoiceCallConnectionState,
  ) => {
    const ended = response.events.find(event => event.type === 'ended');
    setCallState({
      callId: response.callId,
      connectionState,
      sourceLabel: callState().sourceLabel,
      nextSequence: response.nextSequence,
      completedTurns: completedTurnsFromEvents(response.events, callState().completedTurns),
      closed: response.closed,
      ...(ended ? { terminalReason: ended.reason } : {}),
    });
  };

  const handleVoiceCallEvents = (events: readonly VoiceCallEventResponse[]) => {
    const transcriptSegments: TranscriptSegment[] = [];
    for (const event of events) {
      if (event.type === 'userTurn') {
        const text = event.correctedTranscript || event.transcript || event.commandText;
        if (text.trim().length > 0) {
          transcriptSegments.push({
            speaker: 'user',
            text,
            timestamp: event.turnIndex,
          });
        }
        setStatus(event.userRequestedEnd ? 'ended' : 'thinking');
      } else if (event.type === 'assistantAudio') {
        void assistantAudioPlayback.play(event).catch(() => undefined);
        if (event.text.trim().length > 0) {
          transcriptSegments.push({
            speaker: 'agent',
            text: event.text,
            timestamp: event.turnIndex,
          });
        }
        setStatus('assistant-speaking');
      } else if (event.type === 'ended') {
        setStatus('ended');
      }
    }
    if (transcriptSegments.length > 0) {
      setTranscript(existing => [...existing, ...transcriptSegments]);
    }
  };

  const pushVoiceChunk = (
    callId: string,
    chunk: VoiceCaptureChunk,
    last: boolean,
  ): Promise<VoiceCallChunkResponse> => {
    const upload = chunkUploadQueue
      .catch(() => undefined)
      .then(async () => {
        const sequence = nextVoiceChunkSequence;
        nextVoiceChunkSequence += 1;
        const response = await svc.api.pushVoiceCallChunk(callId, {
          audioBase64: chunk.audioBase64,
          contentType: WAV_CONTENT_TYPE,
          sequence,
          last,
        });
        nextVoiceChunkSequence = Math.max(nextVoiceChunkSequence, response.nextSequence);
        handleVoiceCallEvents(response.events);
        updateCallStateFromChunkResponse(response, response.closed ? 'ended' : status());
        return response;
      });
    chunkUploadQueue = upload;
    void upload.catch(() => {
      setStatus('error');
      setCallState({
        ...callState(),
        connectionState: 'error',
        terminalReason: format(t`chunk upload failed`),
      });
    });
    return upload;
  };

  const buildVoiceCallStartRequest = (): VoiceCallStartRequest => {
    const mode = audioMode();
    const request: VoiceCallStartRequest = {
      source: voiceSourceForAudioMode(mode),
      requireLeaderOnFirstTurn: mode === 'always-on',
      webUi: {
        route: '/settings',
      },
      sourceContext: [
        {
          key: 'webui.route',
          source: 'webUi',
          summary: 'Settings voice tab',
          resourceUri: 'ah://webui/settings',
          requiresScreenOrChannelConsent: false,
        },
        {
          key: 'webui.audioMode',
          source: 'webUi',
          summary: mode,
          requiresScreenOrChannelConsent: false,
        },
        {
          key: 'webui.audioTransport',
          source: 'webUi',
          summary: 'rest-wav-chunks',
          requiresScreenOrChannelConsent: false,
        },
      ],
      consent: {
        policyId: 'webui-settings-voice',
        readCallContext: true,
        readSourceContext: true,
        exposeContextOutsideCall: false,
        mutateTasksOrSessions: false,
        launchOrStopAgents: false,
        useScreenOrChannelContext: screenMode() !== 'off',
      },
    };
    const voiceId = ttsVoice();
    const leader = optionalNonEmpty(leaderPhrase());
    const wake = optionalNonEmpty(wakePhrase());
    if (voiceId) {
      request.ttsVoice = voiceId;
    }
    if (leader) {
      request.leader = leader;
    }
    if (wake) {
      request.leaderSuffix = wake;
    }
    return request;
  };

  const startVoiceCall = async () => {
    if (callState().callId && !callState().closed) {
      return;
    }
    setStatus('connecting');
    setTranscript([]);
    chunkUploadQueue = Promise.resolve(undefined);
    setCallState({
      callId: null,
      connectionState: 'connecting',
      sourceLabel: format(t`WebUI settings`),
      nextSequence: 0,
      completedTurns: 0,
      closed: false,
    });
    try {
      const response = await svc.api.startVoiceCall(buildVoiceCallStartRequest());
      nextVoiceChunkSequence = response.nextSequence;
      setCallState(callStateFromStartResponse(response, 'connecting'));
      try {
        activeCaptureController = await svc.voice.startCapture({
          onCaptureState: captureState => {
            setMicPermission('granted');
            setStatus(captureState);
            setCallState({
              ...callState(),
              connectionState: captureState,
            });
          },
          onChunk: chunk => {
            setStatus('user-speaking');
            void pushVoiceChunk(response.callId, chunk, false);
          },
        });
        setMicPermission('granted');
        setStatus('listening');
        setCallState(callStateFromStartResponse(response, 'listening'));
      } catch (captureError) {
        activeCaptureController = null;
        setMicPermission(microphonePermissionFromCaptureError(captureError));
        await svc.api.finalizeVoiceCall(response.callId).catch(() => undefined);
        setStatus('error');
        setCallState({
          ...callStateFromStartResponse(response, 'error'),
          closed: true,
          terminalReason: format(t`microphone capture failed`),
        });
      }
    } catch {
      setStatus('error');
      setCallState({
        callId: null,
        connectionState: 'error',
        sourceLabel: format(t`WebUI settings`),
        nextSequence: 0,
        completedTurns: 0,
        closed: true,
        terminalReason: format(t`start failed`),
      });
    }
  };

  const stopVoiceCall = async () => {
    assistantAudioPlayback.stop();
    const activeCallId = callState().callId;
    if (!activeCallId || callState().closed) {
      const controller = activeCaptureController;
      activeCaptureController = null;
      await controller?.stop().catch(() => null);
      setStatus('idle');
      setCallState({
        callId: null,
        connectionState: 'idle',
        sourceLabel: format(t`WebUI settings`),
        nextSequence: 0,
        completedTurns: 0,
        closed: true,
      });
      return;
    }
    let attemptedFinalize = false;
    try {
      const controller = activeCaptureController;
      activeCaptureController = null;
      const finalChunk = await controller?.stop().catch(() => null);
      if (finalChunk) {
        const finalChunkResponse = await pushVoiceChunk(activeCallId, finalChunk, true);
        if (finalChunkResponse.closed) {
          setStatus('ended');
          return;
        }
      } else {
        await chunkUploadQueue.catch(() => undefined);
        if (callState().closed) {
          setStatus('ended');
          return;
        }
      }
      attemptedFinalize = true;
      const response = await svc.api.finalizeVoiceCall(activeCallId);
      handleVoiceCallEvents(response.events);
      setStatus('ended');
      setCallState(callStateFromFinalizeResponse(response, 'ended'));
    } catch {
      if (!attemptedFinalize && !callState().closed) {
        await svc.api.finalizeVoiceCall(activeCallId).catch(() => undefined);
      }
      setStatus('error');
      setCallState({
        ...callState(),
        connectionState: 'error',
        closed: true,
        terminalReason: format(t`finalize failed`),
      });
    }
  };

  const interruptAssistantPlayback = () => {
    assistantAudioPlayback.stop();
    setStatus('interrupted');
    setCallState({
      ...callState(),
      connectionState: 'interrupted',
    });
  };

  const previewTtsVoice = async () => {
    const backendId = ttsEngine();
    const voiceId = ttsVoice();
    if (!backendId || !voiceId || ttsPreviewLoading()) {
      return;
    }
    setTtsPreviewLoading(true);
    setTtsPreviewError(null);
    try {
      const preview = await svc.api.previewVoiceTts({
        backendId,
        voiceId,
      });
      const played = await assistantAudioPlayback.playAudio(preview);
      if (!played) {
        setTtsPreviewError(format(t`Preview playback is unavailable`));
      }
    } catch {
      setTtsPreviewError(format(t`Preview failed`));
    } finally {
      setTtsPreviewLoading(false);
    }
  };

  createEffect(() => {
    if (preferencesApplied()) {
      return;
    }
    const preferences = settledUserPreferences();
    if (!preferences) {
      return;
    }
    const voicePreferences = preferences.voice_preferences;
    if (!voicePreferences) {
      setPreferencesApplied(true);
      return;
    }

    if (isVoiceAudioMode(voicePreferences.audio_mode)) {
      setAudioMode(voicePreferences.audio_mode);
    }
    if (isVoiceScreenContextMode(voicePreferences.screen_context_mode)) {
      setScreenMode(voicePreferences.screen_context_mode);
      if (voicePreferences.screen_context_mode !== 'off') {
        setScreenPermission('granted');
      }
    }
    if (
      typeof voicePreferences.leader_phrase === 'string' &&
      voicePreferences.leader_phrase.trim().length > 0
    ) {
      setLeaderPhrase(voicePreferences.leader_phrase);
    }
    if (
      typeof voicePreferences.wake_phrase === 'string' &&
      voicePreferences.wake_phrase.trim().length > 0
    ) {
      setWakePhrase(voicePreferences.wake_phrase);
    }
    setPreferencesApplied(true);
  });

  createEffect(() => {
    if (ttsPreferencesApplied()) {
      return;
    }
    const preferences = settledUserPreferences();
    if (!preferences) {
      return;
    }
    const voicePreferences = preferences.voice_preferences;
    if (!voicePreferences || !hasSavedTtsPreferences()) {
      setTtsPreferencesApplied(true);
      return;
    }
    const response = settledTtsBackends();
    if (!response && !ttsBackends.error) {
      return;
    }
    if (response) {
      const selection = resolveSavedTtsSelection(
        mapTtsBackendsToVoiceEngines(response),
        response.defaultTtsEngineId,
        voicePreferences.tts_engine_id ?? null,
        voicePreferences.tts_voice_id ?? null,
      );
      if (selection) {
        setTtsEngine(selection.engineId);
        setTtsVoice(selection.voiceId);
      }
    }
    setTtsPreferencesApplied(true);
  });

  createEffect(() => {
    const response = settledTtsBackends();
    if (!response) {
      return;
    }
    if (!settledUserPreferences() && !userPreferences.error) {
      return;
    }
    if (hasSavedTtsPreferences()) {
      return;
    }
    const engines = mapTtsBackendsToVoiceEngines(response);
    const selection = resolveTtsSelection(
      engines,
      response.defaultTtsEngineId,
      ttsEngine(),
      ttsVoice(),
    );
    if (!selection) {
      return;
    }
    if (ttsEngine() !== selection.engineId) {
      setTtsEngine(selection.engineId);
    }
    if (ttsVoice() !== selection.voiceId) {
      setTtsVoice(selection.voiceId);
    }
  });

  onCleanup(() => {
    const controller = activeCaptureController;
    activeCaptureController = null;
    void controller?.stop();
    assistantAudioPlayback.dispose();
  });

  return (
    <div class="max-w-2xl space-y-6" data-testid="voice-settings-tab">
      <div>
        <h2 class="text-base font-semibold text-heading">{format(t`Voice Settings`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(t`Configure manager voice call defaults.`)}
        </p>
      </div>
      <VoicePanel
        status={status()}
        duration={0}
        audioMode={audioMode()}
        microphonePermission={micPermission()}
        screenContextPermission={screenPermission()}
        screenContextMode={screenMode()}
        ttsEngines={ttsEngines()}
        selectedTtsEngineId={ttsEngine()}
        selectedTtsVoiceId={ttsVoice()}
        ttsPreviewLoading={ttsPreviewLoading()}
        ttsPreviewError={ttsPreviewError()}
        leaderPhrase={leaderPhrase()}
        wakePhrase={wakePhrase()}
        callState={callState()}
        transcript={transcript()}
        onAudioModeChange={mode => {
          setAudioMode(mode);
          updateVoicePreferences({
            audio_mode: mode,
            always_on_enabled: mode === 'always-on',
          });
        }}
        onRequestMicrophonePermission={() => setMicPermission('granted')}
        onRequestScreenContextPermission={() => setScreenPermission('granted')}
        onScreenContextModeChange={mode => {
          setScreenMode(mode);
          if (mode !== 'off') {
            setScreenPermission('granted');
          }
          updateVoicePreferences({ screen_context_mode: mode });
        }}
        onStartAudio={() => void startVoiceCall()}
        onStopAudio={() => void stopVoiceCall()}
        onStopScreenContext={() => {
          setScreenMode('off');
          updateVoicePreferences({ screen_context_mode: 'off' });
        }}
        onInterruptPlayback={interruptAssistantPlayback}
        onTtsEngineChange={engineId => {
          const engine = ttsEngines().find(engine => engine.id === engineId);
          if (!engine) {
            return;
          }
          const voiceId = engine.voices[0]?.id ?? null;
          setTtsEngine(engine.id);
          setTtsVoice(voiceId);
          setTtsPreviewError(null);
          const updates: UserVoicePreferences = { tts_engine_id: engine.id };
          if (voiceId) {
            updates.tts_voice_id = voiceId;
          }
          updateVoicePreferences(updates);
        }}
        onTtsVoiceChange={voiceId => {
          const engine = ttsEngines().find(engine => engine.id === ttsEngine());
          const voice = engine?.voices.find(voice => voice.id === voiceId);
          if (!voice) {
            return;
          }
          setTtsVoice(voice.id);
          setTtsPreviewError(null);
          updateVoicePreferences({ tts_voice_id: voice.id });
        }}
        onPreviewTtsVoice={() => void previewTtsVoice()}
        onLeaderPhraseChange={value => {
          setLeaderPhrase(value);
          const leader_phrase = optionalNonEmpty(value);
          if (leader_phrase) {
            updateVoicePreferences({ leader_phrase });
          }
        }}
        onWakePhraseChange={value => {
          setWakePhrase(value);
          const wake_phrase = optionalNonEmpty(value);
          if (wake_phrase) {
            updateVoicePreferences({ wake_phrase });
          }
        }}
      />
    </div>
  );
}

/**
 * The settings of one tab as one grouped list: one card (the hairline card
 * surface) with hairline dividers between its rows, so the rows' bordered
 * selects are the only strong edges (Design-System.md, "Borders"); a card per
 * row drew a frame around every control.
 */
const SETTING_GROUP = `divide-y divide-bdr rounded-lg border ${SESSION_CARD_SURFACE}`;

function SettingRow(props: { label: string; description: string; children: JSX.Element }) {
  return (
    <div class="flex items-center justify-between gap-4 p-4">
      <div>
        <p class="text-sm font-medium text-heading">{props.label}</p>
        <p class="text-xs text-secondary">{props.description}</p>
      </div>
      <div>{props.children}</div>
    </div>
  );
}

/** The Default IDE choices: product names, shown as they are in every language. */
const IDE_NAMES = ['VS Code', 'Cursor', 'Windsurf'] as const;

function GeneralSettings() {
  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-base font-semibold text-heading">{format(t`General Settings`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(t`Configure your Agent Harbor preferences.`)}
        </p>
      </div>
      <div class={SETTING_GROUP}>
        <section class="p-4" aria-labelledby="settings-theme-heading">
          <p id="settings-theme-heading" class="text-sm font-medium text-heading">
            {format(t`Theme`)}
          </p>
          <p class="text-xs text-secondary">
            {format(
              t`Choose your color theme. It applies at once; the top bar's menu shows the same choice.`,
            )}
          </p>
          <ThemeList
            layout="page"
            itemTestIdPrefix="settings-theme"
            aria-labelledby="settings-theme-heading"
            class="mt-3"
            data-testid="settings-theme-list"
          />
        </section>
        <SettingRow
          label={format(t`Motion`)}
          description={format(
            t({
              comment: 'System is the name of the motion choice that follows the operating system',
            })`Animations and smooth scrolling. System follows the OS's reduced-motion setting.`,
          )}
        >
          <div class="segmented" role="radiogroup" aria-label={format(t`Motion`)}>
            <For each={MOTION_SETTINGS}>
              {choice => (
                <button
                  type="button"
                  class="segmented-item"
                  role="radio"
                  aria-checked={motionSetting() === choice.id}
                  data-testid={`settings-motion-${choice.id}`}
                  onClick={() => setMotionSetting(choice.id)}
                >
                  {format(MOTION_SETTING_LABEL[choice.id])}
                </button>
              )}
            </For>
          </div>
        </SettingRow>
        <SettingRow
          label={format(t`Motion speed`)}
          description={format(t`How long every animation takes. No effect while motion is off.`)}
        >
          <div class="segmented" role="radiogroup" aria-label={format(t`Motion speed`)}>
            <For each={MOTION_SPEEDS}>
              {speed => (
                <button
                  type="button"
                  class="segmented-item"
                  role="radio"
                  aria-checked={motionSpeed() === speed.id}
                  aria-disabled={!motionEnabled()}
                  title={motionSpeedTitle(speed)}
                  data-testid={`settings-motion-speed-${speed.id}`}
                  onClick={() => motionEnabled() && setMotionSpeed(speed.id)}
                >
                  {format(MOTION_SPEED_LABEL[speed.id])}
                </button>
              )}
            </For>
          </div>
        </SettingRow>
        <SettingRow
          label={format(t({ ctx: 'interface language' })`Language`)}
          description={format(
            t`The interface language. Text from agents and the server stays as they wrote it.`,
          )}
        >
          <LanguageSetting />
        </SettingRow>
        <SettingRow
          label={format(t`Default IDE`)}
          description={format(t`IDE to open when launching workspaces`)}
        >
          <select>
            <For each={IDE_NAMES}>{ide => <option>{ide}</option>}</For>
          </select>
        </SettingRow>
        <SettingRow
          label={format(t`Activity Lines`)}
          description={format(t`Number of activity lines shown on task cards`)}
        >
          <input type="number" value="3" min="1" max="10" class="input w-20" />
        </SettingRow>
      </div>
    </div>
  );
}

function KeyboardSettings() {
  const shortcuts = [
    { action: format(t`New Draft Task`), keys: 'Ctrl+N' },
    { action: format(t`Navigate Up`), keys: '↑' },
    { action: format(t`Navigate Down`), keys: '↓' },
    { action: format(t`Launch Task`), keys: 'Enter' },
    { action: format(t`New Line`), keys: 'Shift+Enter' },
    { action: format(t`Next Field`), keys: 'Tab' },
    { action: format(t`Previous Field`), keys: 'Shift+Tab' },
    { action: format(t`Open Settings`), keys: '⌘+,' },
    { action: format(t({ ctx: 'verb' })`Search`), keys: 'Ctrl+F' },
    // The top bar search box's global shortcuts, from their one registry
    // (specs/Hub-Synced-Session-Search.md, HSS-AREQ9).
    ...SEARCH_BOX_SHORTCUTS.map(shortcut => ({
      action: shortcut.label,
      keys: searchShortcutKeysBothPlatforms(shortcut),
    })),
    { action: format(t`Close/Cancel`), keys: 'Esc' },
  ];

  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-base font-semibold text-heading">{format(t`Keyboard Shortcuts`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(t`View and customize keyboard shortcuts.`)}
        </p>
      </div>
      <div class={`overflow-hidden rounded-lg border ${SESSION_CARD_SURFACE}`}>
        <table class="w-full text-sm">
          <thead>
            <tr class="border-b border-bdr">
              <th class="px-4 py-3 text-start text-xs font-medium uppercase text-secondary">
                {format(t`Action`)}
              </th>
              <th class="px-4 py-3 text-end text-xs font-medium uppercase text-secondary">
                {format(t`Shortcut`)}
              </th>
            </tr>
          </thead>
          <tbody class="divide-y divide-default/60">
            <For each={shortcuts}>
              {s => (
                <tr class="transition-colors hover:bg-surface-hover/50">
                  <td class="px-4 py-3 text-primary">{s.action}</td>
                  <td class="px-4 py-3 text-end">
                    <kbd class="kbd" dir="ltr">
                      {s.keys}
                    </kbd>
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </div>
    </div>
  );
}

/** The Default Agent choices: product names, shown as they are in every language. */
const DEFAULT_AGENT_NAMES = ['Claude Code', 'Codex', 'Copilot'] as const;

function AgentSettings() {
  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-base font-semibold text-heading">{format(t`Agent Settings`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(t`Configure default agent behavior and preferences.`)}
        </p>
      </div>
      <div class={SETTING_GROUP}>
        <SettingRow
          label={format(t`Default Agent`)}
          description={format(t`Agent used for new tasks when none selected`)}
        >
          <select>
            <For each={DEFAULT_AGENT_NAMES}>{agent => <option>{agent}</option>}</For>
          </select>
        </SettingRow>
        <SettingRow
          label={format(t`Sandbox Mode`)}
          description={format(t`Default sandbox configuration for new tasks`)}
        >
          <select>
            <option>{format(t`Docker (Recommended)`)}</option>
            <option>{format(t`Copy-on-Write`)}</option>
            <option>{format(t({ comment: 'No sandbox' })`None`)}</option>
          </select>
        </SettingRow>
        <SettingRow
          label={format(t`Working Copy Mode`)}
          description={format(t`How agent workspaces are managed`)}
        >
          <select>
            <option>{format(t`Isolated Copy`)}</option>
            <option>{format(t`In-Place`)}</option>
          </select>
        </SettingRow>
      </div>
    </div>
  );
}

function ActiveAgentsSettings() {
  const agents = [
    { name: 'Claude Code', model: 'Claude Opus 4.6', active: true },
    { name: 'Codex', model: 'GPT-5.2', active: true },
    { name: 'Copilot', model: 'GPT-4 Turbo', active: false },
    { name: 'Gemini', model: 'Gemini 3', active: false },
  ];

  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-base font-semibold text-heading">{format(t`Active Agents`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(t`Manage which agents are available for task creation.`)}
        </p>
      </div>
      <div class="space-y-3">
        <For each={agents}>
          {agent => (
            <div
              class={`flex items-center justify-between rounded-lg border ${SESSION_CARD_SURFACE} p-4 transition-all duration-base`}
            >
              <div>
                <p class="text-sm font-medium text-heading">{agent.name}</p>
                <p class="text-xs text-secondary">{agent.model}</p>
              </div>
              <div
                class={`flex h-5 w-9 cursor-pointer items-center rounded-full px-0.5 transition-colors ${agent.active ? 'bg-brand/60' : 'bg-surface-hover'}`}
              >
                <div
                  class={`h-4 w-4 rounded-full transition-transform ${agent.active ? 'translate-x-4 bg-brand' : 'translate-x-0 bg-secondary'}`}
                />
              </div>
            </div>
          )}
        </For>
      </div>
    </div>
  );
}

/**
 * Extensions settings panel (EX5 / D9).
 *
 * Views and edits the effective default Extensions set via the `/api/v1/extensions`
 * REST endpoints (list / add / remove). The `installed` and `clamped` diagnostics
 * from the list response are surfaced as badges so the operator can see which
 * defaults are backed by the local store and which the monotonic policy floor
 * clamped. See `specs/Extensions.md`.
 */
function ExtensionsSettings() {
  const svc = services();
  const [extensions, { refetch }] = createResource<ExtensionsListResponse>(() =>
    svc.api.listExtensions(),
  );
  const [newExtra, setNewExtra] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  /** The list, or nothing while the read failed (a failed resource throws when read). */
  const list = () => (extensions.error ? undefined : extensions());
  const installedSet = createMemo(() => new Set(list()?.installed ?? []));
  const clampedSet = createMemo(() => new Set(list()?.clamped ?? []));

  const handleAdd = async (event: Event) => {
    event.preventDefault();
    const name = newExtra().trim();
    if (name.length === 0 || busy()) return;
    setBusy(true);
    setError(null);
    try {
      await svc.api.addExtra({ name });
      setNewExtra('');
      await refetch();
    } catch (err) {
      setError(err instanceof Error ? err.message : format(t`Failed to add Extension`));
    } finally {
      setBusy(false);
    }
  };

  const handleRemove = async (name: string) => {
    if (busy()) return;
    setBusy(true);
    setError(null);
    try {
      await svc.api.removeExtra(name);
      await refetch();
    } catch (err) {
      setError(err instanceof Error ? err.message : format(t`Failed to remove Extension`));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-base font-semibold text-heading">{format(t`Extensions`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(
            t({
              comment: 'Followed by the configuration key [extensions] default, shown as code',
            })`Manage the default Extensions applied to new tasks. Adds and removes edit this user-scoped set:`,
          )}{' '}
          <code dir="ltr">{format(verbatim('[extensions] default'))}</code>
        </p>
      </div>

      <Show when={error()}>
        <div
          role="alert"
          class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-sm text-danger"
        >
          {error()}
        </div>
      </Show>

      <form class="flex gap-2" onSubmit={handleAdd}>
        <input
          type="text"
          value={newExtra()}
          onInput={event => setNewExtra(event.currentTarget.value)}
          dir="ltr"
          placeholder={format(
            t({
              comment: 'Syntax hint: keep the brackets and the @; the words may be translated',
            })`extra-name[@version]`,
          )}
          aria-label={format(t`Extension name to add`)}
          class="input flex-1"
        />
        <button
          type="submit"
          disabled={busy() || newExtra().trim().length === 0}
          class="btn btn-primary"
        >
          {format(t({ ctx: 'verb' })`Add`)}
        </button>
      </form>

      <Show
        when={!extensions.loading}
        fallback={<p class="text-sm text-secondary">{format(t`Loading Extensions…`)}</p>}
      >
        <Show
          when={!extensions.error}
          fallback={
            <div
              role="alert"
              class="flex items-center gap-3 text-sm text-status-error-text"
              data-testid="extensions-list-error"
            >
              <span>
                {(() => {
                  const reason =
                    extensions.error instanceof Error
                      ? extensions.error.message
                      : String(extensions.error);
                  return format(
                    t({
                      comment: "reason is the server's or the browser's error text",
                    })`The Extensions could not be read: ${reason}`,
                  );
                })()}
              </span>
              <button type="button" class="btn btn-secondary btn-sm" onClick={() => void refetch()}>
                {format(t`Retry`)}
              </button>
            </div>
          }
        >
          <div class="space-y-3">
            <Show
              when={(list()?.default.length ?? 0) > 0}
              fallback={
                <p class="text-sm text-secondary">{format(t`No default Extensions configured.`)}</p>
              }
            >
              <For each={list()?.default ?? []}>
                {name => (
                  <div
                    class={`flex items-center justify-between rounded-lg border ${SESSION_CARD_SURFACE} p-4`}
                  >
                    <div class="flex items-center gap-2">
                      <p class="text-sm font-medium text-heading">{name}</p>
                      <Show when={installedSet().has(name)}>
                        <span class="rounded-full bg-brand/20 px-2 py-0.5 text-xs text-brand">
                          {format(t({ comment: 'An Extension badge' })`installed`)}
                        </span>
                      </Show>
                      <Show when={clampedSet().has(name)}>
                        <span class="rounded-full bg-danger/20 px-2 py-0.5 text-xs text-danger">
                          {format(
                            t({
                              comment: 'An Extension badge: the policy floor clamped this default',
                            })`clamped`,
                          )}
                        </span>
                      </Show>
                    </div>
                    <button
                      type="button"
                      disabled={busy()}
                      onClick={() => void handleRemove(name)}
                      aria-label={format(
                        t({ comment: 'name is an Extension name' })`Remove ${name}`,
                      )}
                      class="rounded-lg border border-bdr px-3 py-1.5 text-sm text-secondary transition-colors hover:border-danger/50 hover:text-danger disabled:cursor-not-allowed disabled:opacity-50"
                    >
                      {format(t`Remove`)}
                    </button>
                  </div>
                )}
              </For>
            </Show>
          </div>
        </Show>
      </Show>
    </div>
  );
}

const DEFAULT_SCOPES: ExtensionOptionsScope[] = ['org', 'team', 'workspace', 'repo'];

/** Parse a `key=value,key2=value2` options string into an option map. */
function parseOptionsInput(raw: string): Record<string, string> {
  const options: Record<string, string> = {};
  for (const pair of raw.split(',')) {
    const trimmed = pair.trim();
    if (trimmed.length === 0) continue;
    const eq = trimmed.indexOf('=');
    if (eq <= 0) continue;
    options[trimmed.slice(0, eq).trim()] = trimmed.slice(eq + 1).trim();
  }
  return options;
}

/**
 * Per-scope default editors (EX17 / EX16 disabled card).
 *
 * A scope picker (`org` / `team` / `workspace` / `repo`) selects the target; the
 * editor reads that scope's enabled set (`GET /api/v1/extensions/defaults`) and edits
 * it (`PUT /api/v1/extensions/defaults`), writing the `extensions.<name>.enabled` (and any
 * `extensions.<name>.options.<key>`) keys of the `extensions` fragment at that scope. A
 * disabled Extension in the set renders its EX16 remediation card in place of the row.
 * See `specs/Extensions-Marketplace-WebUI.md` §"Per-Workspace / Per-Repository
 * Default Editors".
 */
/**
 * The per-scope Extensions default editors (EX17 / EX16), a panel of the Extensions
 * tab. On its own (a component story) it takes its services as a prop.
 */
export function ExtensionsDefaultEditors(props: { services?: SettingsServices } = {}) {
  const svc = props.services ?? services();
  const [scope, setScope] = createSignal<ExtensionOptionsScope>('org');
  const [defaults, { refetch }] = createResource<ExtensionDefaultsResponse, ExtensionOptionsScope>(
    scope,
    async currentScope => {
      try {
        return await svc.api.getExtensionDefaults(currentScope);
      } catch {
        // Keep the editor usable even when the scope cannot be read.
        return { scope: currentScope, enabled: [] };
      }
    },
  );
  const [newName, setNewName] = createSignal('');
  const [newOptions, setNewOptions] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  const handleAdd = async (event: Event) => {
    event.preventDefault();
    const name = newName().trim();
    if (name.length === 0 || busy()) return;
    setBusy(true);
    setError(null);
    try {
      const options = parseOptionsInput(newOptions());
      const entry = Object.keys(options).length > 0 ? { name, options } : { name };
      await svc.api.setExtensionDefaults({ scope: scope(), add: [entry] });
      setNewName('');
      setNewOptions('');
      await refetch();
    } catch (err) {
      setError(err instanceof Error ? err.message : format(t`Failed to enable Extension`));
    } finally {
      setBusy(false);
    }
  };

  const handleRemove = async (name: string) => {
    if (busy()) return;
    setBusy(true);
    setError(null);
    try {
      await svc.api.setExtensionDefaults({ scope: scope(), remove: [name] });
      await refetch();
    } catch (err) {
      setError(err instanceof Error ? err.message : format(t`Failed to disable Extension`));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="max-w-2xl space-y-6" data-testid="extensions-default-editors">
      <div>
        <h2 class="text-base font-semibold text-heading">{format(t`Default editors`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(
            t({
              comment:
                'extensions is a configuration fragment name; followed by the key extensions.<name>.enabled, shown as code',
            })`Toggle Extensions into a scope's enabled set with per-scope option overrides. Edits write these keys of the extensions fragment at the chosen scope:`,
          )}{' '}
          <code dir="ltr">{format(verbatim('extensions.<name>.enabled'))}</code>
        </p>
      </div>

      <div class="flex items-center gap-2">
        <label class="text-xs text-secondary" for="defaults-scope">
          {format(t`Scope`)}
        </label>
        <select
          id="defaults-scope"
          aria-label={format(t`Default editor scope`)}
          value={scope()}
          onChange={event => setScope(event.currentTarget.value as ExtensionOptionsScope)}
        >
          <For each={DEFAULT_SCOPES}>{s => <option value={s}>{s}</option>}</For>
        </select>
      </div>

      <Show when={error()}>
        <div
          role="alert"
          class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-sm text-danger"
        >
          {error()}
        </div>
      </Show>

      <form class="flex flex-wrap gap-2" onSubmit={handleAdd}>
        <input
          type="text"
          value={newName()}
          onInput={event => setNewName(event.currentTarget.value)}
          dir="ltr"
          placeholder={format(
            t({
              comment: 'Syntax hint: keep the brackets and the @; the words may be translated',
            })`extra-name[@version]`,
          )}
          aria-label={format(t`Extension name to enable`)}
          class="input flex-1"
        />
        <input
          type="text"
          value={newOptions()}
          onInput={event => setNewOptions(event.currentTarget.value)}
          dir="ltr"
          placeholder={format(
            t({
              comment: 'Syntax hint: keep the = and the commas; the words may be translated',
            })`key=value, key2=value2`,
          )}
          aria-label={format(t`Option overrides`)}
          class="input flex-1"
        />
        <button
          type="submit"
          disabled={busy() || newName().trim().length === 0}
          class="btn btn-primary"
        >
          {format(t({ ctx: 'verb' })`Enable`)}
        </button>
      </form>

      <Show
        when={!defaults.loading}
        fallback={<p class="text-sm text-secondary">{format(t`Loading scope defaults…`)}</p>}
      >
        <div class="space-y-3" data-testid="scope-enabled-set">
          <Show
            when={(defaults()?.enabled.length ?? 0) > 0}
            fallback={<p class="text-sm text-secondary">{format(t`No defaults at this scope.`)}</p>}
          >
            <For each={defaults()?.enabled ?? []}>
              {(entry: ExtensionEnablementEntry) => {
                const card = buildDisabledCard(entry);
                return (
                  <Show
                    when={card}
                    fallback={
                      <div
                        class={`flex items-center justify-between rounded-lg border ${SESSION_CARD_SURFACE} p-4`}
                      >
                        <div class="flex items-center gap-2">
                          <p class="text-sm font-medium text-heading">
                            {entry.title ?? entry.name}
                          </p>
                          <span class="chip chip-brand">
                            {format(t({ comment: 'An Extension badge' })`enabled`)}
                          </span>
                          <Show when={entry.options && Object.keys(entry.options).length > 0}>
                            <span
                              class="rounded bg-surface-hover px-1.5 py-0.5 text-[11px] text-secondary"
                              dir="ltr"
                            >
                              {Object.entries(entry.options ?? {})
                                .map(([k, v]) => `${k}=${v}`)
                                .join(', ')}
                            </span>
                          </Show>
                        </div>
                        <button
                          type="button"
                          disabled={busy()}
                          onClick={() => void handleRemove(entry.name)}
                          aria-label={(() => {
                            const name = entry.name;
                            return format(
                              t({ comment: 'name is an Extension name' })`Disable ${name}`,
                            );
                          })()}
                          class="btn btn-secondary"
                        >
                          {format(t`Remove`)}
                        </button>
                      </div>
                    }
                  >
                    {/* EX16 disabled card — remediation in place of the live row. */}
                    <div
                      class="rounded-xl border border-danger/40 bg-danger/5 p-4"
                      data-testid={`disabled-card-${entry.name}`}
                      role="note"
                    >
                      <div class="flex items-center gap-2">
                        <p class="text-sm font-medium text-heading">{card!.title}</p>
                        <span class="chip chip-error">
                          {format(t({ comment: 'An Extension badge' })`disabled`)}
                        </span>
                      </div>
                      <Show when={card!.reason}>
                        <p class="mt-1 text-xs text-secondary">{card!.reason}</p>
                      </Show>
                      <Show when={card!.markdown}>
                        <Markdown
                          source={card!.markdown!}
                          class="mt-2 max-w-[75ch] rounded-lg bg-surface-inset px-3 py-2 text-[13px] text-primary"
                        />
                      </Show>
                    </div>
                  </Show>
                );
              }}
            </For>
          </Show>
        </div>
      </Show>

      <Show when={(defaults()?.effective?.length ?? 0) > 0}>
        <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-4`}>
          <h3 class="text-sm font-semibold text-heading">
            {format(
              t({
                comment: 'The union of the enabled Extensions of every scope',
              })`Effective (union)`,
            )}
          </h3>
          <div class="mt-2 flex flex-wrap gap-1.5" data-testid="effective-union">
            <For each={defaults()?.effective ?? []}>
              {entry => (
                <span class="rounded-full bg-surface-hover px-2 py-0.5 text-xs text-primary">
                  {entry.name}
                </span>
              )}
            </For>
          </div>
        </div>
      </Show>
    </div>
  );
}
