/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createEffect, createMemo, createSignal, For, Show, onCleanup } from 'solid-js';

import { Icon } from './Icon';

type Model = {
  count: number;
  model: string;
};

type ModelItemHandlers = {
  increment: (model: Model) => void;
  decrement: (model: Model) => void;
  reset: (model: Model) => void;
};

type ModelItemProps = {
  model: Model;
} & ModelItemHandlers;

type CountButtonProps = {
  model: Model;
  size: 'sm' | 'md';
} & Pick<ModelItemHandlers, 'increment' | 'decrement'>;

const countIconClass =
  'bg-surface-hover border border-default rounded-[110px] cursor-pointer hover:border-brand/30';

const CountButtons = (props: CountButtonProps) => (
  <>
    <Icon
      as="button"
      variant="minus"
      wrapperSize={props.size}
      type="button"
      aria-label="Decrease model count"
      iconProps={{ 'aria-hidden': 'true' }}
      onClick={() => props.decrement(props.model)}
      wrapperClass={`${countIconClass} ${props.size === 'sm' ? 'p-1' : 'p-2'}`}
    />
    <output
      aria-label={`${props.model.count} selected count`}
      aria-live="polite"
      class={`
        font-manrope text-[12px] leading-normal font-medium text-brand
      `}
    >
      {props.model.count}
    </output>
    <Icon
      as="button"
      variant="plus"
      wrapperSize={props.size}
      type="button"
      aria-label="Increase model count"
      iconProps={{ 'aria-hidden': 'true' }}
      onClick={() => props.increment(props.model)}
      wrapperClass={`${countIconClass} ${props.size === 'sm' ? 'p-1' : 'p-2'}`}
    />
  </>
);

const ModelBadge = (props: ModelItemProps) => (
  <li
    class={`
      flex items-center gap-1 rounded-full border border-brand/30
      bg-surface-overlay p-1
    `}
  >
    <CountButtons
      model={props.model}
      size="sm"
      increment={props.increment}
      decrement={props.decrement}
    />
    <span
      class={`
        text-[12px] leading-normal font-semibold tracking-[-0.24px]
        text-secondary
      `}
    >
      {props.model.model}
    </span>
    <Icon
      as="button"
      variant="close"
      wrapperSize="sm"
      type="button"
      aria-label="Reset model count"
      iconProps={{ 'aria-hidden': 'true' }}
      onClick={() => props.reset(props.model)}
      wrapperClass="cursor-pointer rounded-full border border-red-500/50 hover:border-red-400"
    />
  </li>
);

const ModelOption = (props: ModelItemProps) => (
  <li
    role="option"
    aria-selected={props.model.count > 0}
    class={`
      group flex items-center gap-2 bg-surface-overlay p-2
      first:rounded-t-lg
      last:rounded-b-lg
      hover:bg-surface-hover
    `}
  >
    <CountButtons
      model={props.model}
      size="md"
      increment={props.increment}
      decrement={props.decrement}
    />
    <span
      class={`
        text-[14px] leading-normal font-medium text-secondary
        group-hover:font-bold group-hover:text-primary
      `}
    >
      {props.model.model}
    </span>
  </li>
);

export const ModelsDropdown = (props: { compact?: boolean }) => {
  const [isOpen, setIsOpen] = createSignal(false);
  const [models, setModels] = createSignal<Model[]>([
    { count: 0, model: 'Claude 3.5 Sonnet' },
    { count: 0, model: 'Claude 3.5' },
    { count: 0, model: 'Claude 3' },
  ]);
  let dropdownRef: Element;

  const updateModel = (name: string, updater: (count: number) => number) => {
    setModels(prev =>
      prev.map(m => (m.model === name ? { ...m, count: Math.max(0, updater(m.count)) } : m)),
    );
  };
  const incrementModelCount = (model: Model) => updateModel(model.model, c => c + 1);
  const decrementModelCount = (model: Model) => updateModel(model.model, c => c - 1);
  const resetModelCount = (model: Model) => updateModel(model.model, () => 0);

  const selectedModels = createMemo(() => models().filter(model => model.count > 0));
  const hasSelectedModels = createMemo(() => selectedModels().length > 0);

  const toggleDropdown = () => {
    setIsOpen(prev => !prev);
  };

  createEffect(() => {
    if (!isOpen()) return;

    const handleClickOutside = (event: MouseEvent) => {
      if (!dropdownRef) return;
      const path = event.composedPath();
      if (!path.includes(dropdownRef)) {
        setIsOpen(false);
      }
    };

    window.addEventListener('click', handleClickOutside);
    onCleanup(() => window.removeEventListener('click', handleClickOutside));
  });

  return (
    <section
      ref={el => {
        dropdownRef = el;
      }}
      aria-label="Model selection"
      class={`relative w-fit ${props.compact ? 'min-w-0' : 'min-w-[431px]'}`}
    >
      <div
        classList={{
          'items-start': hasSelectedModels(),
          'items-center': !hasSelectedModels(),
        }}
        class={`flex gap-2 rounded-lg border border-default bg-surface-card ${props.compact ? 'px-2 py-0.5' : 'px-3 py-1'}`}
        role="group"
        aria-label="Selected models"
      >
        <Icon
          aria-hidden="true"
          variant="models"
          as="div"
          wrapperSize={props.compact ? 'sm' : 'md'}
        />
        <ul
          class="m-0 flex flex-1 list-none flex-wrap items-center gap-1 p-0"
          aria-label="Selected models"
        >
          <Show
            when={hasSelectedModels()}
            fallback={
              <li
                class={`
                  ${props.compact ? 'text-[10px]' : 'text-[14px]'} leading-normal font-medium tracking-[-0.14px]
                  text-muted
                `}
                aria-hidden="true"
              >
                Models
              </li>
            }
          >
            <For each={selectedModels()}>
              {model => (
                <ModelBadge
                  model={model}
                  increment={incrementModelCount}
                  decrement={decrementModelCount}
                  reset={resetModelCount}
                />
              )}
            </For>
          </Show>
        </ul>
        <Icon
          as="button"
          variant="arrow-down"
          wrapperSize="md"
          type="button"
          aria-label={isOpen() ? 'Hide model list' : 'Show model list'}
          aria-expanded={isOpen()}
          aria-haspopup="listbox"
          onClick={toggleDropdown}
          iconProps={{ 'aria-hidden': 'true' }}
          wrapperClass="ml-auto transition-transform duration-200"
          wrapperClassList={{
            'rotate-180': isOpen(),
          }}
        />
      </div>
      <Show when={isOpen()}>
        <ul
          class={`
            absolute right-0 left-0 z-10 mt-1 list-none rounded-lg border
            border-default bg-surface-overlay p-0 shadow-lg shadow-black/30
          `}
          aria-label="Available models"
          role="listbox"
        >
          <For
            each={models()}
            fallback={
              <li
                class={`
                  p-2 text-[14px] leading-normal font-medium tracking-[-0.14px]
                  text-muted
                `}
              >
                No models found
              </li>
            }
          >
            {model => (
              <ModelOption
                model={model}
                increment={incrementModelCount}
                decrement={decrementModelCount}
                reset={resetModelCount}
              />
            )}
          </For>
        </ul>
      </Show>
    </section>
  );
};
