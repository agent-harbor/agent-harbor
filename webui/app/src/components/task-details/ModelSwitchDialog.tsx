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

import { For, Show, createEffect, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

import type { ModelSwitchVM } from '../../pages/task-details/session-models';
import { modelLabel } from '@agent-harbor/webui-shared/lib/model-display-name';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import {
  anchoredPopupPosition,
  anchoredPopupStyle,
  followAnchor,
  type AnchoredPopupPosition,
} from '@agent-harbor/webui-shared/lib/popup-position';

/** The popup's width (POP-7). */
const WIDTH = 448;

export function ModelSwitchDialog(props: {
  vm: ModelSwitchVM;
  /** The chip it opens from; the dialog is anchored to it. */
  anchor?: () => HTMLElement | undefined;
}): JSX.Element {
  const vm = props.vm;
  /** Where the popup goes: above or below its chip, start-aligned, kept on screen (POP-11). */
  const [position, setPosition] = createSignal<AnchoredPopupPosition>();
  const shownAnchor = () => {
    const anchor = props.anchor?.();
    const rect = anchor?.getBoundingClientRect();
    return anchor && rect && (rect.width > 0 || rect.height > 0) ? anchor : undefined;
  };
  // While open it follows the chip (the card's row re-flows as its data arrives).
  createEffect(() => {
    if (!vm.open()) return;
    const place = () => {
      const anchor = shownAnchor();
      setPosition(anchor ? anchoredPopupPosition(anchor, WIDTH) : undefined);
    };
    place();
    onCleanup(followAnchor(shownAnchor, place));
  });
  const placement = (): JSX.CSSProperties | undefined => {
    const at = position();
    return at ? { ...anchoredPopupStyle(at), 'overflow-y': 'auto' } : undefined;
  };
  /** The confirmation's lead: the agent software and model the session resumes under. */
  const confirmLead = () => {
    const agent = vm.chosenAgent()?.name ?? '';
    const model = modelLabel(vm.modelId());
    return format(
      t({
        comment:
          'Confirmation of an agent-software switch; agent is the agent software (e.g. Claude Code), model its model',
      })`The session will be stopped and resumed under ${agent} (${model}).`,
    );
  };
  const applyLabel = (): string => {
    if (vm.step() === 'switching') return format(t`Switching…`);
    if (!vm.changesAgent()) return format(t`Switch model`);
    if (vm.step() !== 'confirm') return format(t`Switch agent…`);
    const agent = vm.chosenAgent()?.name;
    return agent
      ? format(
          t({
            comment: 'Confirms an agent-software switch; agent is the agent software (e.g. Codex)',
          })`Stop and resume under ${agent}`,
        )
      : format(t`Stop and resume`);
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
            class={`popup-surface p-3 text-[13px] ${placement() ? 'fixed' : 'w-full max-w-md'}`}
            role="dialog"
            aria-modal="true"
            aria-labelledby="model-switch-title"
            data-testid="model-switch-dialog"
            data-step={vm.step()}
          >
            <h2 id="model-switch-title" class="mb-2 text-[13px] font-semibold text-heading">
              {vm.step() === 'confirm'
                ? format(t`Switch the agent software?`)
                : format(t`Model of the session`)}
            </h2>
            <Show
              when={vm.step() !== 'confirm'}
              fallback={
                <div data-testid="model-switch-confirm">
                  <p class="text-secondary">
                    <strong class="text-heading">{confirmLead()}</strong>{' '}
                    {format(
                      t`Its history carries over, but some of the tool history may not be reproduced exactly by the other agent (fidelity).`,
                    )}
                  </p>
                </div>
              }
            >
              <Show
                when={vm.catalog()}
                fallback={
                  <p class="popup-item-meta">{vm.error() ? '' : format(t`Reading the models…`)}</p>
                }
              >
                <div
                  class="segmented mb-2 flex w-full flex-wrap"
                  role="radiogroup"
                  aria-label={format(t`Agent software`)}
                  data-testid="model-switch-agents"
                >
                  <For each={vm.agents()}>
                    {agent => (
                      <button
                        type="button"
                        role="radio"
                        aria-checked={vm.agentId() === agent.id}
                        class="segmented-item"
                        data-testid={`model-switch-agent-${agent.id}`}
                        onClick={() => vm.chooseAgent(agent.id)}
                      >
                        {agent.name}
                        <Show when={agent.id === vm.catalog()?.current.agentId}>
                          <span class="text-[11px] font-normal text-muted">
                            {format(
                              t({
                                comment: 'Marks the agent software the session runs now',
                              })`(current)`,
                            )}
                          </span>
                        </Show>
                      </button>
                    )}
                  </For>
                </div>
                <div
                  role="radiogroup"
                  aria-label={format(t`Model`)}
                  data-testid="model-switch-models"
                >
                  <For each={vm.chosenAgent()?.models ?? []}>
                    {model => (
                      <label class="popup-item cursor-pointer">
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
                          class="popup-item-meta min-w-0 truncate font-mono"
                          dir="ltr"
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
                          <span class="popup-item-meta ms-auto">
                            {format(
                              t({ comment: 'Marks the model the session runs now' })`current`,
                            )}
                          </span>
                        </Show>
                      </label>
                    )}
                  </For>
                </div>
                <Show when={vm.changesAgent()}>
                  <p
                    class="mt-2 text-xs text-status-warning-text"
                    data-testid="model-switch-agent-note"
                  >
                    {format(t`Another agent software: the session is stopped and resumed.`)}
                  </p>
                </Show>
              </Show>
            </Show>
            <Show when={vm.error()}>
              {message => (
                <p
                  class="mt-3 rounded-md border border-status-error/40 bg-status-error/10 px-2 py-1.5 text-xs text-status-error-text"
                  role="alert"
                  data-testid="model-switch-error"
                >
                  {message()}
                </p>
              )}
            </Show>
            <div class="mt-3 flex justify-end gap-2">
              <button
                type="button"
                class="btn btn-secondary"
                disabled={vm.step() === 'switching'}
                data-testid="model-switch-cancel"
                onClick={() => (vm.step() === 'confirm' ? vm.backToChoice() : vm.close())}
              >
                {vm.step() === 'confirm' ? format(t`Back`) : format(t`Cancel`)}
              </button>
              <button
                type="button"
                class="btn btn-primary"
                disabled={!vm.canApply()}
                aria-busy={vm.step() === 'switching' ? 'true' : undefined}
                data-testid="model-switch-apply"
                onClick={() => void vm.apply()}
              >
                {applyLabel()}
              </button>
            </div>
          </div>
        </div>
      </Portal>
    </Show>
  );
}
