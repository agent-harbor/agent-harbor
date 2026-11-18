/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For, Show, createMemo, createSignal, onCleanup, onMount } from 'solid-js';

import { apiClient, type Session, type UserPreferences } from '../../lib/api';
import {
  DEFAULT_OPEN_IDE_PREFERENCE,
  OPEN_IDE_OPTIONS,
  buildOpenIdeTaskUrl,
  buildRemoteIdeInstructions,
  isLocalConnectionMode,
  isOpenIdePreference,
  normalizeOpenIdePreference,
  type OpenIdeTaskLinkInput,
  type OpenIdePreference,
  type PlatformConnectionMode,
} from '../../viewmodel/open-ide-vm';

export interface OpenInIdePreferencesClient {
  getUserPreferences(): Promise<UserPreferences>;
  updateUserPreferences(preferences: Partial<UserPreferences>): Promise<UserPreferences>;
}

export interface OpenInIdeButtonProps {
  taskId: string;
  session?: Session | null;
  platformMode: PlatformConnectionMode;
  preferencesClient?: OpenInIdePreferencesClient;
  initialIdePreference?: OpenIdePreference;
  autoLoadPreference?: boolean;
  openExternal?: (url: string) => void;
  copyText?: (text: string) => Promise<void> | void;
  controlId?: string;
  /**
   * `full` (the default): the editor select and the Open IDE button. `icon`:
   * the button alone, as a 28 px icon of the page top bar. `editor`: the
   * select alone, compact, for the page status bar. Instances on one page keep
   * the chosen editor in step.
   */
  variant?: 'full' | 'icon' | 'editor';
  /**
   * With `icon`: 24 px, as the breadcrumb's small icons (the copy-branch
   * button), with a narrow caret beside the icon that lists the editors, so
   * the choice stays reachable without the status bar's select.
   */
  small?: boolean;
}

/** Tells the other instances on the page that the editor changed. */
const PREFERENCE_EVENT = 'ah:open-ide-preference';

function openExternalUrl(url: string): void {
  if (typeof window === 'undefined') return;
  window.open(url, '_self', 'noopener');
}

async function copyToClipboard(text: string): Promise<void> {
  if (typeof navigator === 'undefined' || !navigator.clipboard) return;
  await navigator.clipboard.writeText(text);
}

export function OpenInIdeButton(props: OpenInIdeButtonProps) {
  const preferencesClient = createMemo(() => props.preferencesClient ?? apiClient);
  const [selectedIde, setSelectedIde] = createSignal<OpenIdePreference>(
    normalizeOpenIdePreference(props.initialIdePreference ?? DEFAULT_OPEN_IDE_PREFERENCE),
  );
  // Whether the user has an editor stored (or picked one here): until then the
  // link says `ide=ask`, and the app asks once (AUL-AREQ3).
  const [ideChosen, setIdeChosen] = createSignal(props.initialIdePreference !== undefined);
  const [remoteInstructionsOpen, setRemoteInstructionsOpen] = createSignal(false);
  const [editorMenuOpen, setEditorMenuOpen] = createSignal(false);
  let root: HTMLDivElement | undefined;
  const [errorMessage, setErrorMessage] = createSignal<string | null>(null);
  const [copyFeedback, setCopyFeedback] = createSignal<string | null>(null);
  const controlId = createMemo(() => props.controlId ?? 'open-ide-preference');
  const variant = () => props.variant ?? 'full';

  const sessionId = createMemo(() => props.session?.id ?? undefined);
  const workspace = createMemo(() => props.session?.workspace ?? null);
  const openInput = createMemo<OpenIdeTaskLinkInput>(() => {
    const input: OpenIdeTaskLinkInput = {
      taskId: props.taskId,
      idePreference: ideChosen() ? selectedIde() : 'ask',
    };
    const currentSessionId = sessionId();
    const currentWorkspace = workspace();
    if (currentSessionId !== undefined) input.sessionId = currentSessionId;
    if (currentWorkspace !== null) input.workspace = currentWorkspace;
    return input;
  });

  const remoteInstructions = createMemo(() => buildRemoteIdeInstructions(openInput()));

  onMount(() => {
    if (props.autoLoadPreference === false) return;
    void preferencesClient()
      .getUserPreferences()
      .then(preferences => {
        // A pick made while this loaded wins over what was stored.
        if (pickedHere) return;
        setSelectedIde(normalizeOpenIdePreference(preferences.open_ide_preference));
        setIdeChosen(isOpenIdePreference(preferences.open_ide_preference));
      })
      .catch(() => {
        // Preference loading should never block the primary Open IDE action.
      });
  });

  // Another instance (the status bar's select) picked an editor: follow it.
  onMount(() => {
    if (typeof window === 'undefined') return;
    const onPicked = (event: Event) => {
      const preference = (event as CustomEvent<string>).detail;
      if (!isOpenIdePreference(preference)) return;
      pickedHere = true;
      setSelectedIde(preference);
      setIdeChosen(true);
    };
    window.addEventListener(PREFERENCE_EVENT, onPicked);
    onCleanup(() => window.removeEventListener(PREFERENCE_EVENT, onPicked));
  });

  let pickedHere = false;
  const persistIdePreference = (value: string) => {
    // The "not set" entry is not a choice.
    if (!isOpenIdePreference(value)) return;
    const preference = value;
    pickedHere = true;
    if (selectedIde() === preference && ideChosen()) return;
    setSelectedIde(preference);
    setIdeChosen(true);
    setErrorMessage(null);
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent(PREFERENCE_EVENT, { detail: preference }));
    }
    void preferencesClient()
      .updateUserPreferences({ open_ide_preference: preference })
      .then(preferences => {
        setSelectedIde(normalizeOpenIdePreference(preferences.open_ide_preference ?? preference));
      })
      .catch(error => {
        setErrorMessage(error instanceof Error ? error.message : 'Failed to save IDE preference');
      });
  };

  const handleOpenClick = () => {
    setErrorMessage(null);
    setCopyFeedback(null);
    if (!isLocalConnectionMode(props.platformMode)) {
      setRemoteInstructionsOpen(true);
      return;
    }

    try {
      const url = buildOpenIdeTaskUrl(openInput());
      (props.openExternal ?? openExternalUrl)(url);
    } catch (error) {
      setErrorMessage(error instanceof Error ? error.message : 'Failed to build IDE deep link');
    }
  };

  const handleCopy = async (key: string, text: string) => {
    setErrorMessage(null);
    try {
      await (props.copyText ?? copyToClipboard)(text);
      setCopyFeedback(key);
    } catch (error) {
      setErrorMessage(error instanceof Error ? error.message : 'Failed to copy command');
    }
  };

  // The editor menu closes on Escape and on a press outside the control.
  onMount(() => {
    if (typeof document === 'undefined') return;
    const onDown = (event: PointerEvent) => {
      if (editorMenuOpen() && root && !root.contains(event.target as Node))
        setEditorMenuOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && editorMenuOpen()) {
        event.preventDefault();
        setEditorMenuOpen(false);
      }
    };
    document.addEventListener('pointerdown', onDown);
    document.addEventListener('keydown', onKey);
    onCleanup(() => {
      document.removeEventListener('pointerdown', onDown);
      document.removeEventListener('keydown', onKey);
    });
  });

  const editorLabel = () =>
    ideChosen() ? (OPEN_IDE_OPTIONS.find(option => option.id === selectedIde())?.label ?? '') : '';
  const iconTitle = () => (editorLabel() ? `Open in IDE (${editorLabel()})` : 'Open in IDE');

  return (
    <div
      ref={root}
      class={`relative flex items-center ${props.small ? 'gap-0' : 'gap-1'}`}
      // The status bar's editor select and the top bar's icon are on one page: distinct ids.
      data-testid={variant() === 'editor' ? 'open-ide-editor-select' : 'open-ide-control'}
    >
      <Show when={variant() !== 'icon'}>
        <label class="sr-only" for={controlId()}>
          Preferred IDE
        </label>
        <select
          id={controlId()}
          class={
            variant() === 'editor'
              ? 'h-5 rounded border border-bdr bg-surface-page px-1 text-[11px] text-secondary focus:border-brand/50 focus:outline-none'
              : 'rounded border border-bdr bg-surface-hover px-2 py-1 text-xs text-secondary focus:border-brand/50 focus:outline-none'
          }
          title="The editor Open IDE opens"
          value={ideChosen() ? selectedIde() : ''}
          onInput={event => persistIdePreference(event.currentTarget.value)}
          onChange={event => persistIdePreference(event.currentTarget.value)}
          data-testid="open-ide-preference"
        >
          {/* Until an editor is stored the link says ide=ask and the app asks once (AUL-AREQ3). */}
          <Show when={!ideChosen()}>
            <option value="" disabled>
              Editor: ask
            </option>
          </Show>
          <For each={OPEN_IDE_OPTIONS}>
            {option => <option value={option.id}>{option.label}</option>}
          </For>
        </select>
      </Show>

      <Show when={variant() !== 'editor'}>
        <button
          type="button"
          class={
            variant() === 'icon'
              ? `inline-flex ${props.small ? 'h-6 w-6' : 'h-7 w-7'} flex-none items-center justify-center rounded-md text-secondary transition-colors duration-150 hover:bg-surface-hover hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60`
              : 'inline-flex items-center gap-1 rounded border border-bdr px-2 py-1 text-xs text-secondary transition-colors duration-200 hover:border-cyan-500/50 hover:text-brand focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400'
          }
          title={variant() === 'icon' ? iconTitle() : undefined}
          aria-label={variant() === 'icon' ? iconTitle() : undefined}
          onClick={handleOpenClick}
          data-testid="open-ide-button"
          aria-haspopup={isLocalConnectionMode(props.platformMode) ? undefined : 'dialog'}
          aria-expanded={
            isLocalConnectionMode(props.platformMode) ? undefined : remoteInstructionsOpen()
          }
        >
          <Show
            when={variant() === 'icon'}
            fallback={
              <svg class="h-3.5 w-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M4 5a2 2 0 012-2h8l6 6v10a2 2 0 01-2 2H6a2 2 0 01-2-2V5z"
                />
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M14 3v6h6"
                />
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M9 15l2 2 4-4"
                />
              </svg>
            }
          >
            {/* Code brackets: "open the code". */}
            <svg
              class={props.small ? 'h-3.5 w-3.5' : 'h-4 w-4'}
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M10 20l4-16m4 4l4 4-4 4M6 16l-4-4 4-4"
              />
            </svg>
          </Show>
          <Show when={variant() !== 'icon'}>
            <span>Open IDE</span>
          </Show>
        </button>
      </Show>

      {/* The small icon's editor choice: a caret listing the editors. */}
      <Show when={variant() === 'icon' && props.small}>
        <button
          type="button"
          class="inline-flex h-6 w-3 flex-none items-center justify-center rounded text-muted transition-colors hover:bg-surface-hover hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60"
          title="The editor Open in IDE opens"
          aria-label="Choose the editor Open in IDE opens"
          aria-haspopup="listbox"
          aria-expanded={editorMenuOpen()}
          data-testid="open-ide-editor-toggle"
          onClick={() => setEditorMenuOpen(open => !open)}
        >
          <svg
            class="h-2.5 w-2.5"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
            aria-hidden="true"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="3"
              d="M19 9l-7 7-7-7"
            />
          </svg>
        </button>
        <Show when={editorMenuOpen()}>
          <div
            class="absolute left-0 top-full z-50 mt-1 w-44 rounded-lg border border-bdr bg-surface-card py-1 shadow-lg shadow-black/40"
            role="listbox"
            aria-label="Editor"
            data-testid="open-ide-editor-menu"
          >
            <For each={OPEN_IDE_OPTIONS}>
              {option => (
                <button
                  type="button"
                  role="option"
                  aria-selected={ideChosen() && selectedIde() === option.id}
                  class="flex w-full items-center justify-between gap-2 px-3 py-1.5 text-left text-xs text-secondary hover:bg-surface-hover hover:text-heading"
                  data-testid={`open-ide-editor-option-${option.id}`}
                  onClick={() => {
                    persistIdePreference(option.id);
                    setEditorMenuOpen(false);
                  }}
                >
                  <span>{option.label}</span>
                  <Show when={ideChosen() && selectedIde() === option.id}>
                    <span class="text-brand" aria-hidden="true">
                      ✓
                    </span>
                  </Show>
                </button>
              )}
            </For>
          </div>
        </Show>
      </Show>

      <Show when={remoteInstructionsOpen()}>
        <div
          role="dialog"
          aria-label="Remote IDE instructions"
          class={`absolute ${props.small ? 'left-0' : 'right-0'} top-8 z-20 w-96 max-w-[calc(100vw-2rem)] rounded border border-bdr bg-surface-card p-3 shadow-xl`}
          data-testid="open-ide-remote-instructions"
        >
          <div class="mb-2 flex items-center justify-between gap-3">
            <div>
              <div class="text-xs font-semibold text-heading">Remote workspace</div>
              <div class="text-[11px] text-muted">{remoteInstructions().host}</div>
            </div>
            <button
              type="button"
              class="rounded px-1.5 py-1 text-xs text-muted hover:bg-surface-hover hover:text-primary focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
              onClick={() => setRemoteInstructionsOpen(false)}
            >
              Close
            </button>
          </div>

          <div class="space-y-2 text-xs">
            <div>
              <div class="mb-1 text-[11px] uppercase text-muted">SSH</div>
              <div class="flex items-center gap-2">
                <code
                  class="min-w-0 flex-1 overflow-x-auto rounded border border-bdr bg-surface-page px-2 py-1 text-[11px] text-primary"
                  data-testid="open-ide-ssh-command"
                >
                  {remoteInstructions().sshCommand}
                </code>
                <button
                  type="button"
                  class="rounded border border-bdr px-2 py-1 text-[11px] text-secondary hover:text-brand"
                  onClick={() => void handleCopy('ssh', remoteInstructions().sshCommand)}
                  data-testid="copy-ssh-command"
                >
                  Copy
                </button>
              </div>
            </div>

            <div>
              <div class="mb-1 text-[11px] uppercase text-muted">
                {remoteInstructions().ide.label}
              </div>
              <div class="flex items-center gap-2">
                <code
                  class="min-w-0 flex-1 overflow-x-auto rounded border border-bdr bg-surface-page px-2 py-1 text-[11px] text-primary"
                  data-testid="open-ide-remote-command"
                >
                  {remoteInstructions().ideCommand}
                </code>
                <button
                  type="button"
                  class="rounded border border-bdr px-2 py-1 text-[11px] text-secondary hover:text-brand"
                  onClick={() => void handleCopy('ide', remoteInstructions().ideCommand)}
                  data-testid="copy-remote-ide-command"
                >
                  Copy
                </button>
              </div>
            </div>

            <Show when={remoteInstructions().devcontainerName}>
              <p class="text-[11px] text-muted" data-testid="open-ide-devcontainer-note">
                Reopen the workspace in devcontainer {remoteInstructions().devcontainerName}.
              </p>
            </Show>

            <Show when={copyFeedback()}>
              <p class="text-[11px] text-brand" data-testid="open-ide-copy-feedback">
                Copied {copyFeedback() === 'ssh' ? 'SSH command' : 'IDE command'}.
              </p>
            </Show>
          </div>
        </div>
      </Show>

      <Show when={errorMessage()}>
        <span class="text-xs text-status-error" data-testid="open-ide-error">
          {errorMessage()}
        </span>
      </Show>
    </div>
  );
}
