/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The model dialog of the instructions card's centre group (the operator,
 * 2026-11-19): the main session's model. It lists the models of the
 * session's agent software first (a live switch); choosing another agent
 * software asks for a confirmation that the session will be stopped and
 * resumed and that some tool history may not carry over exactly
 * (specs/Agent-Session-Supervision.md, the restart-backed transition and its
 * fidelity preflight). A view of `ModelSwitchVM`.
 *
 * Anchored to the model chip that opens it, like every popup of the card
 * (TDP-AREQ24: "Every popup and the dialog are anchored to their chip"): it
 * opens above the chip (the card sits at the bottom of the page), or below
 * it when there is more room there. Without a laid-out chip (the group
 * dropped on a squeezed card) it is centred.
 */

import { For, Show, onCleanup, onMount, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

import type { ModelSwitchVM } from '../../pages/task-details/session-models';
import { modelLabel } from '@agent-harbor/webui-shared/lib/model-display-name';

/** The gap between the chip and the dialog, and the least margin to the window's edge (px). */
const GAP = 6;
const MARGIN = 8;
/** The dialog's width (px): `max-w-md`. */
const WIDTH = 448;

export function ModelSwitchDialog(props: {
  vm: ModelSwitchVM;
  /** The chip it opens from; the dialog is anchored to it. */
  anchor?: () => HTMLElement | undefined;
}): JSX.Element {
  const vm = props.vm;
  /** Where the dialog goes: above or below the chip, its left edge kept on screen. */
  const placement = (): JSX.CSSProperties | undefined => {
    const rect = props.anchor?.()?.getBoundingClientRect();
    if (!rect || (rect.width === 0 && rect.height === 0)) return undefined;
    const width = Math.min(WIDTH, window.innerWidth - 2 * MARGIN);
    const left = Math.max(
      MARGIN,
      Math.min(rect.left + rect.width / 2 - width / 2, window.innerWidth - width - MARGIN),
    );
    const above = rect.top >= window.innerHeight - rect.bottom;
    return {
      position: 'fixed',
      left: `${left}px`,
      width: `${width}px`,
      ...(above
        ? { bottom: `${window.innerHeight - rect.top + GAP}px` }
        : { top: `${rect.bottom + GAP}px` }),
      'max-height': `${(above ? rect.top : window.innerHeight - rect.bottom) - GAP - MARGIN}px`,
      'overflow-y': 'auto',
    };
  };
  onMount(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || !vm.open()) return;
      event.preventDefault();
      event.stopPropagation();
      if (vm.step() === 'confirm') vm.backToChoice();
      else vm.close();
    };
    document.addEventListener('keydown', onKey, true);
    onCleanup(() => document.removeEventListener('keydown', onKey, true));
  });
  const button =
    'rounded px-3 py-1.5 text-xs font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 disabled:cursor-not-allowed disabled:opacity-50';
  return (
    <Show when={vm.open()}>
      <Portal>
        <div
          class={`fixed inset-0 z-[60] ${placement() ? '' : 'flex items-center justify-center p-4'}`}
          onClick={event => {
            if (event.target === event.currentTarget) vm.close();
          }}
        >
          <div
            style={placement()}
            class="popup-surface w-full max-w-md p-4 text-xs"
            role="dialog"
            aria-modal="true"
            aria-labelledby="model-switch-title"
            data-testid="model-switch-dialog"
            data-step={vm.step()}
          >
            <h2 id="model-switch-title" class="mb-3 text-sm font-semibold text-heading">
              {vm.step() === 'confirm' ? 'Switch the agent software?' : 'Model of the session'}
            </h2>
            <Show
              when={vm.step() !== 'confirm'}
              fallback={
                <div data-testid="model-switch-confirm">
                  <p class="text-secondary">
                    The session will be <strong class="text-heading">stopped</strong> and{' '}
                    <strong class="text-heading">resumed under {vm.chosenAgent()?.name}</strong> (
                    {modelLabel(vm.modelId())}). Its history carries over, but some of the tool
                    history may not be reproduced exactly by the other agent (fidelity).
                  </p>
                </div>
              }
            >
              <Show
                when={vm.catalog()}
                fallback={<p class="text-muted">{vm.error() ? '' : 'Reading the models…'}</p>}
              >
                <div
                  class="mb-3 flex flex-wrap gap-1"
                  role="radiogroup"
                  aria-label="Agent software"
                  data-testid="model-switch-agents"
                >
                  <For each={vm.agents()}>
                    {agent => (
                      <button
                        type="button"
                        role="radio"
                        aria-checked={vm.agentId() === agent.id}
                        class={`${button} border ${
                          vm.agentId() === agent.id
                            ? 'border-brand/50 bg-brand/15 text-brand'
                            : 'border-bdr-subtle text-secondary hover:text-heading'
                        }`}
                        data-testid={`model-switch-agent-${agent.id}`}
                        onClick={() => vm.chooseAgent(agent.id)}
                      >
                        {agent.name}
                        <Show when={agent.id === vm.catalog()?.current.agentId}>
                          <span class="ml-1 text-[10px] text-muted">(current)</span>
                        </Show>
                      </button>
                    )}
                  </For>
                </div>
                <div role="radiogroup" aria-label="Model" data-testid="model-switch-models">
                  <For each={vm.chosenAgent()?.models ?? []}>
                    {model => (
                      <label class="flex cursor-pointer items-center gap-2 rounded px-2 py-1.5 hover:bg-surface-hover">
                        <input
                          type="radio"
                          name="model-switch-model"
                          checked={vm.modelId() === model.id}
                          onChange={() => vm.chooseModel(model.id)}
                          data-testid={`model-switch-model-${model.id}`}
                        />
                        <span class="text-primary" title={model.id}>
                          {modelLabel(model.id)}
                        </span>
                        <span
                          class="font-mono text-[10px] text-muted"
                          data-testid="model-switch-model-id"
                        >
                          {model.id}
                        </span>
                        <Show
                          when={
                            vm.agentId() === vm.catalog()?.current.agentId &&
                            model.id === vm.catalog()?.current.modelId
                          }
                        >
                          <span class="text-[10px] text-muted">current</span>
                        </Show>
                      </label>
                    )}
                  </For>
                </div>
                <Show when={vm.changesAgent()}>
                  <p class="mt-2 text-amber-300" data-testid="model-switch-agent-note">
                    Another agent software: the session is stopped and resumed.
                  </p>
                </Show>
              </Show>
            </Show>
            <Show when={vm.error()}>
              {message => (
                <p
                  class="mt-3 rounded border border-red-500/40 bg-red-500/10 px-2 py-1.5 text-red-300"
                  role="alert"
                  data-testid="model-switch-error"
                >
                  {message()}
                </p>
              )}
            </Show>
            <div class="mt-4 flex justify-end gap-2">
              <button
                type="button"
                class={`${button} text-secondary hover:text-heading`}
                disabled={vm.step() === 'switching'}
                data-testid="model-switch-cancel"
                onClick={() => (vm.step() === 'confirm' ? vm.backToChoice() : vm.close())}
              >
                {vm.step() === 'confirm' ? 'Back' : 'Cancel'}
              </button>
              <button
                type="button"
                class={`${button} bg-cyan-500 text-gray-950 hover:bg-cyan-400`}
                disabled={!vm.canApply()}
                data-testid="model-switch-apply"
                onClick={() => void vm.apply()}
              >
                {vm.step() === 'switching'
                  ? 'Switching…'
                  : vm.changesAgent()
                    ? vm.step() === 'confirm'
                      ? `Stop and resume under ${vm.chosenAgent()?.name ?? 'it'}`
                      : 'Switch agent…'
                    : 'Switch model'}
              </button>
            </div>
          </div>
        </div>
      </Portal>
    </Show>
  );
}
