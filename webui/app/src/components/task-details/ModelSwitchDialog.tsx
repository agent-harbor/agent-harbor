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
 */

import { For, Show, onCleanup, onMount, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

import type { ModelSwitchVM } from '../../pages/task-details/session-models';

export function ModelSwitchDialog(props: { vm: ModelSwitchVM }): JSX.Element {
  const vm = props.vm;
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
          class="fixed inset-0 z-[60] flex items-center justify-center bg-black/50 p-4"
          onClick={event => {
            if (event.target === event.currentTarget) vm.close();
          }}
        >
          <div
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
                    {vm.chosenAgent()?.models.find(m => m.id === vm.modelId())?.name}). Its history
                    carries over, but some of the tool history may not be reproduced exactly by the
                    other agent (fidelity).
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
                        <span class="text-primary">{model.name}</span>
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
