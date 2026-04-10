/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Launch options modal for advanced task configuration.
 * Mirrors the TUI's launch options dialog with sandbox, agent,
 * and delivery settings.
 */

import { Show, For, createSignal } from 'solid-js';

export interface LaunchOptionsModalProps {
  isOpen: boolean;
  onClose: () => void;
  onApply: (options: LaunchOptions) => void;
}

export interface LaunchOptions {
  sandboxProfile: string;
  workingCopyMode: string;
  fsSnapshots: boolean;
  interactiveMode: boolean;
  deliveryMethod: string;
  desktopSession: boolean;
  desktopSessionName: string;
  sharedDesktopSession: boolean;
}

const DEFAULT_OPTIONS: LaunchOptions = {
  sandboxProfile: 'docker',
  workingCopyMode: 'copy',
  fsSnapshots: true,
  interactiveMode: true,
  deliveryMethod: 'pr',
  desktopSession: false,
  desktopSessionName: '',
  sharedDesktopSession: false,
};

export function LaunchOptionsModal(props: LaunchOptionsModalProps) {
  const [options, setOptions] = createSignal<LaunchOptions>({ ...DEFAULT_OPTIONS });

  const updateOption = <K extends keyof LaunchOptions>(key: K, value: LaunchOptions[K]) => {
    setOptions(prev => ({ ...prev, [key]: value }));
  };

  return (
    <Show when={props.isOpen}>
      <div
        class="fixed inset-0 z-50 flex items-center justify-center bg-black/60"
        onClick={() => props.onClose()}
      >
        <div
          class="w-full max-w-2xl rounded-xl border border-gray-700 bg-gray-900 shadow-2xl"
          onClick={e => e.stopPropagation()}
        >
          {/* Header */}
          <div class="flex items-center justify-between border-b border-gray-800 px-6 py-4">
            <h2 class="text-lg font-bold text-white">Advanced Launch Options</h2>
            <button
              onClick={() => props.onClose()}
              class="text-gray-400 hover:text-white transition-colors"
              aria-label="Close"
            >
              ✕
            </button>
          </div>

          {/* Body - 2 column layout */}
          <div class="grid grid-cols-1 md:grid-cols-2 gap-6 p-6">
            {/* Left column - Options */}
            <div class="space-y-6">
              <OptionSection title="Sandbox & Environment">
                <SelectOption
                  label="Sandbox Profile"
                  value={options().sandboxProfile}
                  options={['docker', 'copy-on-write', 'none']}
                  labels={['Docker', 'Copy-on-Write', 'None']}
                  onChange={v => updateOption('sandboxProfile', v)}
                />
                <SelectOption
                  label="Working Copy Mode"
                  value={options().workingCopyMode}
                  options={['copy', 'in-place']}
                  labels={['Isolated Copy', 'In-Place']}
                  onChange={v => updateOption('workingCopyMode', v)}
                />
                <ToggleOption
                  label="FS Snapshots"
                  checked={options().fsSnapshots}
                  onChange={v => updateOption('fsSnapshots', v)}
                />
              </OptionSection>

              <OptionSection title="Agent Configuration">
                <ToggleOption
                  label="Interactive Mode"
                  checked={options().interactiveMode}
                  onChange={v => updateOption('interactiveMode', v)}
                />
              </OptionSection>

              <OptionSection title="Desktop Session">
                <ToggleOption
                  label="Enable Desktop Session"
                  checked={options().desktopSession}
                  onChange={v => updateOption('desktopSession', v)}
                />
                <Show when={options().desktopSession}>
                  <div class="flex items-center justify-between">
                    <span class="text-sm text-gray-300">Session Name (blank for auto)</span>
                    <input
                      type="text"
                      value={options().desktopSessionName}
                      onInput={e => updateOption('desktopSessionName', e.currentTarget.value)}
                      placeholder="auto"
                      class="w-36 rounded-lg border border-gray-700 bg-gray-800 px-3 py-1.5 text-sm text-gray-200 placeholder-gray-500 focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                    />
                  </div>
                  <ToggleOption
                    label="Allow Shared Session"
                    checked={options().sharedDesktopSession}
                    onChange={v => updateOption('sharedDesktopSession', v)}
                  />
                </Show>
              </OptionSection>

              <OptionSection title="Task Management">
                <SelectOption
                  label="Delivery Method"
                  value={options().deliveryMethod}
                  options={['pr', 'branch', 'patch']}
                  labels={['Pull Request', 'Branch', 'Patch']}
                  onChange={v => updateOption('deliveryMethod', v)}
                />
              </OptionSection>
            </div>

            {/* Right column - Launch shortcuts */}
            <div class="space-y-4">
              <h3 class="text-sm font-bold text-gray-400 uppercase tracking-wide">
                Launch Shortcuts
              </h3>
              <div class="space-y-2">
                <For
                  each={[
                    { key: 't', label: 'Launch in new tab' },
                    { key: 's', label: 'Launch in split' },
                    { key: 'h', label: 'Horizontal split' },
                    { key: 'v', label: 'Vertical split' },
                  ]}
                >
                  {shortcut => (
                    <div class="flex items-center justify-between rounded-lg border border-gray-800 bg-gray-800/50 px-3 py-2">
                      <span class="text-sm text-gray-300">{shortcut.label}</span>
                      <kbd class="rounded border border-gray-700 bg-gray-800 px-2 py-0.5 font-mono text-xs text-gray-400">
                        {shortcut.key}
                      </kbd>
                    </div>
                  )}
                </For>
              </div>
              <div class="mt-4 border-t border-gray-800 pt-4">
                <h4 class="text-xs font-bold text-gray-500 uppercase mb-2">Focus variants</h4>
                <div class="space-y-2">
                  <For
                    each={[
                      { key: 'T', label: 'New tab + focus' },
                      { key: 'S', label: 'Split + focus' },
                      { key: 'H', label: 'Horizontal + focus' },
                      { key: 'V', label: 'Vertical + focus' },
                    ]}
                  >
                    {shortcut => (
                      <div class="flex items-center justify-between rounded-lg border border-gray-800 bg-gray-800/50 px-3 py-2">
                        <span class="text-sm text-gray-300">{shortcut.label}</span>
                        <kbd class="rounded border border-gray-700 bg-gray-800 px-2 py-0.5 font-mono text-xs text-gray-400">
                          {shortcut.key}
                        </kbd>
                      </div>
                    )}
                  </For>
                </div>
              </div>
            </div>
          </div>

          {/* Footer */}
          <div class="flex items-center justify-between border-t border-gray-800 px-6 py-4">
            <div class="text-xs text-gray-500">
              <kbd class="text-gray-400 font-bold">Enter</kbd> Apply
              <span class="mx-2">•</span>
              <kbd class="text-gray-400 font-bold">Esc</kbd> Cancel
              <span class="mx-2">•</span>
              <kbd class="text-gray-400 font-bold">Space</kbd> Edit Value
            </div>
            <div class="flex gap-2">
              <button
                onClick={() => props.onClose()}
                class="rounded-lg border border-gray-700 bg-gray-800 px-4 py-2 text-sm text-gray-300 hover:bg-gray-700 transition-colors"
              >
                Cancel
              </button>
              <button
                onClick={() => {
                  props.onApply(options());
                  props.onClose();
                }}
                class="rounded-lg bg-brand px-4 py-2 text-sm font-medium text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)] transition-all"
              >
                Apply
              </button>
            </div>
          </div>
        </div>
      </div>
    </Show>
  );
}

function OptionSection(props: { title: string; children: any }) {
  return (
    <div>
      <h3 class="mb-3 text-sm font-bold text-gray-400 uppercase tracking-wide">{props.title}</h3>
      <div class="space-y-3">{props.children}</div>
    </div>
  );
}

function SelectOption(props: {
  label: string;
  value: string;
  options: string[];
  labels: string[];
  onChange: (v: string) => void;
}) {
  return (
    <div class="flex items-center justify-between">
      <span class="text-sm text-gray-300">{props.label}</span>
      <select
        value={props.value}
        onChange={e => props.onChange(e.currentTarget.value)}
        class="rounded-lg border border-gray-700 bg-gray-800 px-3 py-1.5 text-sm text-gray-200 focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
      >
        <For each={props.options}>
          {(opt, i) => <option value={opt}>{props.labels[i()]}</option>}
        </For>
      </select>
    </div>
  );
}

function ToggleOption(props: { label: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <div class="flex items-center justify-between">
      <span class="text-sm text-gray-300">{props.label}</span>
      <div
        class={`flex h-5 w-9 cursor-pointer items-center rounded-full px-0.5 transition-colors ${props.checked ? 'bg-brand/60' : 'bg-gray-700'}`}
        onClick={() => props.onChange(!props.checked)}
      >
        <div
          class={`h-4 w-4 rounded-full transition-transform ${props.checked ? 'translate-x-4 bg-brand' : 'translate-x-0 bg-gray-400'}`}
        />
      </div>
    </div>
  );
}
