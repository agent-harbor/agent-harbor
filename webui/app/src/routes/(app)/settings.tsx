/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  createEffect,
  createMemo,
  createResource,
  createSignal,
  For,
  Show,
  type JSX,
} from 'solid-js';
import { Title, Meta } from '@solidjs/meta';
import { VoicePanel } from '~/components/task-details/VoicePanel';
import type { AssistantFinding, TranscriptSegment } from '~/components/task-details/VoicePanel';
import { apiClient, type VoiceTtsBackendsResponse } from '~/lib/api';
import type {
  VoiceAudioMode,
  VoiceCallConnectionState,
  VoiceScreenContextMode,
  VoiceTtsEngine,
} from '~/viewmodel/voice-vm';

const TABS = [
  { id: 'general', label: 'General' },
  { id: 'voice', label: 'Voice' },
  { id: 'keyboard', label: 'Keyboard Shortcuts' },
  { id: 'agents', label: 'Agent Settings' },
  { id: 'active', label: 'Active Agents' },
] as const;

type TabId = (typeof TABS)[number]['id'];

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

export default function Settings(props: { initialTab?: TabId }) {
  const [activeTab, setActiveTab] = createSignal<TabId>(props.initialTab ?? 'general');

  return (
    <>
      <Title>Agent Harbor — Settings</Title>
      <Meta
        name="description"
        content="Configure Agent Harbor settings including theme, keyboard shortcuts, agents, and IDE integration"
      />
      <div class="flex h-full flex-col">
        <div class="border-b border-bdr px-6">
          <nav class="flex gap-0" aria-label="Settings tabs">
            <For each={TABS}>
              {tab => (
                <button
                  onClick={() => setActiveTab(tab.id)}
                  class={`px-4 py-3 text-sm font-medium border-b-2 transition-colors ${
                    activeTab() === tab.id
                      ? 'border-brand text-brand'
                      : 'border-transparent text-secondary hover:text-primary hover:border-muted'
                  }`}
                  aria-selected={activeTab() === tab.id}
                  role="tab"
                >
                  {tab.label}
                </button>
              )}
            </For>
          </nav>
        </div>

        <div class="flex-1 overflow-y-auto p-6">
          <Show when={activeTab() === 'general'}>
            <GeneralSettings />
          </Show>
          <Show when={activeTab() === 'voice'}>
            <VoiceSettings />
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
        </div>
      </div>
    </>
  );
}

function VoiceSettings() {
  const [status, setStatus] = createSignal<VoiceCallConnectionState>('idle');
  const [audioMode, setAudioMode] = createSignal<VoiceAudioMode>('push-to-talk');
  const [screenMode, setScreenMode] = createSignal<VoiceScreenContextMode>('off');
  const [ttsEngine, setTtsEngine] = createSignal<string | null>(null);
  const [ttsVoice, setTtsVoice] = createSignal<string | null>(null);
  const [leaderPhrase, setLeaderPhrase] = createSignal('Harbor');
  const [wakePhrase, setWakePhrase] = createSignal('please');
  const [micPermission, setMicPermission] = createSignal<'prompt' | 'granted'>('prompt');
  const [screenPermission, setScreenPermission] = createSignal<'prompt' | 'granted'>('prompt');
  const [ttsBackends] = createResource(() => apiClient.getVoiceTtsBackends());

  const transcript: TranscriptSegment[] = [
    {
      speaker: 'user',
      text: 'Harbor, please check the active task state.',
      timestamp: 0,
    },
    {
      speaker: 'agent',
      text: 'I am checking task context and keeping the live response short.',
      timestamp: 4,
    },
  ];
  const findings: AssistantFinding[] = [
    {
      id: 'task-context',
      assistant: 'Task context assistant',
      summary: 'Active project and session metadata are available to the manager call.',
      status: 'reported',
      timestamp: 6,
    },
  ];
  const ttsEngines = createMemo(() =>
    mapTtsBackendsToVoiceEngines(
      ttsBackends() ??
        fallbackTtsBackends(
          ttsBackends.error
            ? 'Configured voice engines could not be loaded'
            : 'Loading configured voice engines',
        ),
    ),
  );

  createEffect(() => {
    const response = ttsBackends();
    if (!response) {
      return;
    }
    const engines = mapTtsBackendsToVoiceEngines(response);
    const selectedEngine = engines.find(engine => engine.id === ttsEngine());
    const nextEngine =
      selectedEngine ??
      engines.find(engine => engine.id === response.defaultTtsEngineId) ??
      engines.find(engine => engine.availability === 'available') ??
      engines[0];
    if (!nextEngine) {
      return;
    }
    if (ttsEngine() !== nextEngine.id) {
      setTtsEngine(nextEngine.id);
    }
    const nextVoice =
      nextEngine.voices.find(voice => voice.id === ttsVoice()) ?? nextEngine.voices[0];
    if (nextVoice && ttsVoice() !== nextVoice.id) {
      setTtsVoice(nextVoice.id);
    }
  });

  return (
    <div class="max-w-4xl space-y-6" data-testid="voice-settings-tab">
      <div>
        <h2 class="text-lg font-bold text-heading">Voice Settings</h2>
        <p class="mt-1 text-sm text-secondary">Configure manager voice call defaults.</p>
      </div>
      <VoicePanel
        status={status()}
        duration={status() === 'idle' ? 0 : 28}
        transcription={status() === 'listening' ? 'Checking the active task...' : undefined}
        transcript={transcript}
        assistantFindings={findings}
        audioMode={audioMode()}
        microphonePermission={micPermission()}
        screenContextPermission={screenPermission()}
        screenContextMode={screenMode()}
        ttsEngines={ttsEngines()}
        selectedTtsEngineId={ttsEngine()}
        selectedTtsVoiceId={ttsVoice()}
        leaderPhrase={leaderPhrase()}
        wakePhrase={wakePhrase()}
        callState={{
          callId: status() === 'idle' ? null : 'settings-preview-call',
          connectionState: status() === 'idle' ? 'idle' : status(),
          sourceLabel: 'WebUI settings',
          nextSequence: status() === 'idle' ? 0 : 4,
          completedTurns: status() === 'idle' ? 0 : 2,
          closed: status() === 'idle',
        }}
        onAudioModeChange={mode => {
          setAudioMode(mode);
          setStatus(mode === 'always-on' ? 'listening' : 'idle');
        }}
        onRequestMicrophonePermission={() => setMicPermission('granted')}
        onRequestScreenContextPermission={() => setScreenPermission('granted')}
        onScreenContextModeChange={mode => {
          setScreenMode(mode);
          if (mode !== 'off') {
            setScreenPermission('granted');
          }
        }}
        onStopAudio={() => setStatus('idle')}
        onStopScreenContext={() => setScreenMode('off')}
        onInterruptPlayback={() => setStatus('interrupted')}
        onTtsEngineChange={engineId => {
          setTtsEngine(engineId);
          const engine = ttsEngines().find(engine => engine.id === engineId);
          setTtsVoice(engine?.voices[0]?.id ?? null);
        }}
        onTtsVoiceChange={setTtsVoice}
        onLeaderPhraseChange={setLeaderPhrase}
        onWakePhraseChange={setWakePhrase}
      />
    </div>
  );
}

function SettingRow(props: { label: string; description: string; children: JSX.Element }) {
  return (
    <div class="flex items-center justify-between rounded-xl border border-bdr bg-surface-overlay p-4">
      <div>
        <p class="text-sm font-medium text-heading">{props.label}</p>
        <p class="text-xs text-secondary">{props.description}</p>
      </div>
      <div>{props.children}</div>
    </div>
  );
}

function GeneralSettings() {
  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-lg font-bold text-heading">General Settings</h2>
        <p class="mt-1 text-sm text-secondary">Configure your Agent Harbor preferences.</p>
      </div>
      <div class="space-y-4">
        <SettingRow label="Theme" description="Choose your preferred color theme">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>Dark (Default)</option>
              <option>Light</option>
            </select>
            <svg
              class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M19 9l-7 7-7-7"
              />
            </svg>
          </div>
        </SettingRow>
        <SettingRow label="Default IDE" description="IDE to open when launching workspaces">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>VS Code</option>
              <option>Cursor</option>
              <option>Windsurf</option>
            </select>
            <svg
              class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M19 9l-7 7-7-7"
              />
            </svg>
          </div>
        </SettingRow>
        <SettingRow
          label="Activity Lines"
          description="Number of activity lines shown on task cards"
        >
          <input
            type="number"
            value="3"
            min="1"
            max="10"
            class="w-20 rounded-lg border border-bdr bg-surface-hover px-3 py-2 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
          />
        </SettingRow>
      </div>
    </div>
  );
}

function KeyboardSettings() {
  const shortcuts = [
    { action: 'New Draft Task', keys: 'Ctrl+N' },
    { action: 'Navigate Up', keys: '↑' },
    { action: 'Navigate Down', keys: '↓' },
    { action: 'Launch Task', keys: 'Enter' },
    { action: 'New Line', keys: 'Shift+Enter' },
    { action: 'Next Field', keys: 'Tab' },
    { action: 'Previous Field', keys: 'Shift+Tab' },
    { action: 'Open Settings', keys: '⌘+,' },
    { action: 'Search', keys: 'Ctrl+F' },
    { action: 'Close/Cancel', keys: 'Esc' },
  ];

  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-lg font-bold text-heading">Keyboard Shortcuts</h2>
        <p class="mt-1 text-sm text-secondary">View and customize keyboard shortcuts.</p>
      </div>
      <div class="overflow-hidden rounded-xl border border-bdr bg-surface-overlay">
        <table class="w-full text-sm">
          <thead>
            <tr class="border-b border-bdr">
              <th class="px-4 py-3 text-left text-xs font-medium uppercase text-secondary">
                Action
              </th>
              <th class="px-4 py-3 text-right text-xs font-medium uppercase text-secondary">
                Shortcut
              </th>
            </tr>
          </thead>
          <tbody class="divide-y divide-default/60">
            <For each={shortcuts}>
              {s => (
                <tr class="transition-colors hover:bg-surface-hover/50">
                  <td class="px-4 py-3 text-primary">{s.action}</td>
                  <td class="px-4 py-3 text-right">
                    <kbd class="rounded border border-bdr bg-surface-hover px-2 py-1 font-mono text-xs text-primary">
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

function AgentSettings() {
  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-lg font-bold text-heading">Agent Settings</h2>
        <p class="mt-1 text-sm text-secondary">Configure default agent behavior and preferences.</p>
      </div>
      <div class="space-y-4">
        <SettingRow label="Default Agent" description="Agent used for new tasks when none selected">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>Claude Code</option>
              <option>Codex</option>
              <option>Copilot</option>
            </select>
            <svg
              class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M19 9l-7 7-7-7"
              />
            </svg>
          </div>
        </SettingRow>
        <SettingRow label="Sandbox Mode" description="Default sandbox configuration for new tasks">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>Docker (Recommended)</option>
              <option>Copy-on-Write</option>
              <option>None</option>
            </select>
            <svg
              class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M19 9l-7 7-7-7"
              />
            </svg>
          </div>
        </SettingRow>
        <SettingRow label="Working Copy Mode" description="How agent workspaces are managed">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>Isolated Copy</option>
              <option>In-Place</option>
            </select>
            <svg
              class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M19 9l-7 7-7-7"
              />
            </svg>
          </div>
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
        <h2 class="text-lg font-bold text-heading">Active Agents</h2>
        <p class="mt-1 text-sm text-secondary">
          Manage which agents are available for task creation.
        </p>
      </div>
      <div class="space-y-3">
        <For each={agents}>
          {agent => (
            <div class="flex items-center justify-between rounded-xl border border-default bg-surface-overlay p-4 transition-all duration-200 hover:shadow-[0_0_15px_var(--brand-glow)]">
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
