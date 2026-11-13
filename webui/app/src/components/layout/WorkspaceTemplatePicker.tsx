/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Workspace Template Picker modal (Workspace-Templates M6,
 * `specs/Workspace-Templates.md` "WebUI Surface" item 4).
 *
 * The New Workspace dialog: template cards grouped into **Department-Owner
 * (1 Human Per Department)** and **Zero-Human Autonomous**, a detail pane with
 * the selected template's directories, roles, schedules, triggers, option
 * overrides and `--with <connector>` chips, and a **Dry-run preview** tab.
 *
 * The dry-run preview is derived from the template manifest and the chosen
 * overrides (see `workspace-template-picker-vm.ts`); it writes nothing and it
 * is not the configuration diff of `ah workspace init --dry-run`, which needs a
 * checkout. The modal says so, and shows the exact CLI invocation of the
 * selection. Applying a template is the CLI's job; the host decides what
 * submitting does (`onSubmit`) and reports it back in `notice`.
 */

import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';
import type { WorkspaceTemplateExtension } from '@agent-harbor/rest-client';

import {
  TemplatePickerVM,
  type LoadTemplates,
  type SubmitWorkspaceTemplate,
} from '~/viewmodel/workspace-template-picker-vm';

export interface WorkspaceTemplatePickerProps {
  loadTemplates: LoadTemplates;
  onSubmit: SubmitWorkspaceTemplate;
  onClose: () => void;
}

const SummaryCard = (props: {
  template: WorkspaceTemplateExtension;
  selected: boolean;
  onSelect: () => void;
}) => (
  <button
    type="button"
    class="w-full rounded-lg border p-3 text-left transition-colors focus-visible:ring-2 focus-visible:ring-cyan-400"
    classList={{
      'border-cyan-400 bg-cyan-500/10': props.selected,
      'border-bdr-subtle hover:bg-surface-hover/50': !props.selected,
    }}
    aria-pressed={props.selected}
    data-testid={`template-card-${props.template.name}`}
    onClick={() => props.onSelect()}
  >
    <span class="block font-medium text-heading">
      {props.template.title ?? props.template.name}
    </span>
    <span class="block font-mono text-[11px] text-muted">{props.template.name}</span>
    <span class="mt-1 block text-xs text-secondary">{props.template.description}</span>
    <span class="mt-2 flex flex-wrap gap-1 text-[10px] text-secondary">
      <span class="rounded bg-surface-hover px-1.5 py-0.5">
        {props.template.roles.length} roles
      </span>
      <span class="rounded bg-surface-hover px-1.5 py-0.5">
        {props.template.schedules.length + props.template.triggers.length} heartbeats
      </span>
      <span class="rounded bg-surface-hover px-1.5 py-0.5">
        {props.template.directories.length} directories
      </span>
    </span>
  </button>
);

const Section = (props: { title: string; testId: string; children: any }) => (
  <section class="space-y-1" data-testid={props.testId}>
    <h4 class="text-xs font-semibold uppercase tracking-wider text-secondary">{props.title}</h4>
    {props.children}
  </section>
);

export const WorkspaceTemplatePicker = (props: WorkspaceTemplatePickerProps) => {
  const vm = new TemplatePickerVM({
    loadTemplates: props.loadTemplates,
    submit: props.onSubmit,
  });
  const [state, setState] = createSignal(vm.getState());
  let dialogRef: HTMLDivElement | undefined;

  onMount(() => {
    const unsubscribe = vm.subscribe(setState);
    onCleanup(unsubscribe);
    dialogRef?.focus();
    void vm.load();
  });

  const template = () => state().templates.find(t => t.name === state().selected);
  // `state()` is read first so the view-model getters below re-run on every change.
  const preview = () => (state(), vm.preview());
  const blocked = () => (state(), vm.submitBlockedReason());

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
      onClick={event => {
        if (event.target === event.currentTarget) props.onClose();
      }}
      onKeyDown={event => {
        if (event.key === 'Escape') props.onClose();
      }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="template-picker-title"
        tabindex="-1"
        class="flex max-h-[90vh] w-full max-w-5xl flex-col overflow-hidden rounded-xl border border-bdr-subtle bg-surface-page shadow-2xl"
        data-testid="template-picker"
      >
        <header class="flex items-center justify-between border-b border-bdr-subtle px-4 py-3">
          <h2 id="template-picker-title" class="text-lg font-semibold text-heading">
            New Workspace
          </h2>
          <button
            type="button"
            class="rounded p-1 text-secondary hover:text-heading focus-visible:ring-2 focus-visible:ring-cyan-400"
            aria-label="Close"
            data-testid="template-picker-close"
            onClick={() => props.onClose()}
          >
            <span aria-hidden="true">×</span>
          </button>
        </header>

        <Show
          when={!state().result}
          fallback={
            <div class="space-y-3 p-4" data-testid="template-picker-result">
              <p class="text-sm text-heading" role="status">
                {state().result?.notice ?? 'Request handled.'}
              </p>
              <Show when={!state().result?.applied}>
                <p class="text-xs text-secondary">Apply the template in a checkout with:</p>
                <pre class="overflow-x-auto rounded bg-surface-hover p-2 font-mono text-xs text-heading">
                  {state().result?.request.command}
                </pre>
              </Show>
              <button
                type="button"
                class="rounded bg-brand-primary px-4 py-1.5 text-sm font-medium text-black focus-visible:ring-2 focus-visible:ring-cyan-400"
                onClick={() => props.onClose()}
              >
                Done
              </button>
            </div>
          }
        >
          <div class="grid min-h-0 flex-1 gap-0 overflow-hidden md:grid-cols-[20rem_1fr]">
            <div class="space-y-4 overflow-y-auto border-b border-bdr-subtle p-4 md:border-b-0 md:border-r">
              <Show when={state().loading}>
                <p class="text-sm text-secondary" data-testid="templates-loading">
                  Loading templates…
                </p>
              </Show>
              <Show when={state().loadError}>
                <p class="text-sm text-red-400" role="alert" data-testid="templates-error">
                  Templates could not be loaded: {state().loadError}
                </p>
              </Show>
              <Show when={!state().loading && !state().loadError && state().templates.length === 0}>
                <p class="text-sm text-secondary" data-testid="templates-empty">
                  The server offers no workspace templates.
                </p>
              </Show>
              <Show when={state().problems.length > 0}>
                <ul class="space-y-1 text-xs text-amber-400" data-testid="templates-problems">
                  <For each={state().problems}>{problem => <li>{problem}</li>}</For>
                </ul>
              </Show>
              <For each={(state(), vm.groups())}>
                {group => (
                  <section
                    aria-labelledby={`template-group-${group.mode}`}
                    data-testid={`template-group-${group.mode}`}
                    class="space-y-2"
                  >
                    <h3
                      id={`template-group-${group.mode}`}
                      class="text-sm font-semibold text-heading"
                    >
                      {group.title}
                    </h3>
                    <p class="text-xs text-secondary">{group.blurb}</p>
                    <For each={group.templates}>
                      {entry => (
                        <SummaryCard
                          template={entry}
                          selected={state().selected === entry.name}
                          onSelect={() => vm.selectTemplate(entry.name)}
                        />
                      )}
                    </For>
                  </section>
                )}
              </For>
            </div>

            <div class="min-h-0 space-y-4 overflow-y-auto p-4" data-testid="template-detail">
              <Show
                when={template()}
                fallback={
                  <p class="text-sm text-secondary">Choose a template to see what it sets up.</p>
                }
              >
                {selected => (
                  <>
                    <div>
                      <h3 class="text-base font-semibold text-heading">
                        {selected().title ?? selected().name}
                      </h3>
                      <p class="text-sm text-secondary">{selected().description}</p>
                    </div>

                    <div role="tablist" aria-label="Template detail" class="flex gap-1">
                      <For
                        each={
                          [
                            ['overview', 'Overview'],
                            ['preview', 'Dry-run preview'],
                          ] as const
                        }
                      >
                        {([tab, label]) => (
                          <button
                            type="button"
                            role="tab"
                            id={`template-tab-${tab}`}
                            aria-selected={state().tab === tab}
                            aria-controls={`template-panel-${tab}`}
                            class="rounded-t border-b-2 px-3 py-1 text-sm focus-visible:ring-2 focus-visible:ring-cyan-400"
                            classList={{
                              'border-cyan-400 text-heading': state().tab === tab,
                              'border-transparent text-secondary hover:text-heading':
                                state().tab !== tab,
                            }}
                            onClick={() => vm.setTab(tab)}
                          >
                            {label}
                          </button>
                        )}
                      </For>
                    </div>

                    <Show when={state().tab === 'overview'}>
                      <div
                        role="tabpanel"
                        id="template-panel-overview"
                        aria-labelledby="template-tab-overview"
                        class="space-y-4"
                      >
                        <Section title="Directories" testId="detail-directories">
                          <ul class="font-mono text-xs text-heading">
                            <For each={selected().directories}>{d => <li>{d.path}/</li>}</For>
                          </ul>
                        </Section>
                        <Section title="Roles" testId="detail-roles">
                          <ul class="space-y-0.5 text-xs text-heading">
                            <For each={selected().roles}>
                              {role => (
                                <li>
                                  <span class="font-medium">{role.title ?? role.id}</span>{' '}
                                  <span class="font-mono text-muted">({role.id})</span>
                                  <Show when={role.department}>
                                    <span class="text-secondary"> • {role.department}</span>
                                  </Show>
                                </li>
                              )}
                            </For>
                          </ul>
                        </Section>
                        <Section title="Schedules" testId="detail-schedules">
                          <ul class="space-y-0.5 text-xs text-heading">
                            <For each={selected().schedules}>
                              {schedule => (
                                <li>
                                  {schedule.title ?? schedule.id}{' '}
                                  <code class="font-mono text-secondary">({schedule.cron})</code>
                                  <span class="text-secondary"> → {schedule.target}</span>
                                </li>
                              )}
                            </For>
                            <For each={selected().triggers}>
                              {trigger => (
                                <li>
                                  {trigger.title ?? trigger.id}{' '}
                                  <code class="font-mono text-secondary">({trigger.source})</code>
                                </li>
                              )}
                            </For>
                          </ul>
                        </Section>
                        <Section title="Connectors (--with)" testId="detail-connectors">
                          <Show
                            when={selected().recommendedConnectors.length > 0}
                            fallback={
                              <p class="text-xs text-secondary">This template recommends none.</p>
                            }
                          >
                            <ul class="flex flex-wrap gap-1">
                              <For each={selected().recommendedConnectors}>
                                {connector => (
                                  <li>
                                    <button
                                      type="button"
                                      class="rounded-full border px-2 py-0.5 font-mono text-xs focus-visible:ring-2 focus-visible:ring-cyan-400"
                                      classList={{
                                        'border-cyan-400 bg-cyan-500/20 text-cyan-300':
                                          state().connectors.includes(connector),
                                        'border-bdr-subtle text-secondary hover:text-heading':
                                          !state().connectors.includes(connector),
                                      }}
                                      aria-pressed={state().connectors.includes(connector)}
                                      data-testid={`connector-chip-${connector}`}
                                      onClick={() => vm.toggleConnector(connector)}
                                    >
                                      --with {connector}
                                    </button>
                                  </li>
                                )}
                              </For>
                            </ul>
                          </Show>
                        </Section>
                        <Show when={selected().options.length > 0}>
                          <Section title="Options (--set)" testId="detail-options">
                            <div class="grid gap-2 sm:grid-cols-2">
                              <For each={selected().options}>
                                {option => (
                                  <label class="block text-xs text-secondary">
                                    <span class="block">
                                      {option.label ?? option.key}
                                      <Show when={option.required}>
                                        <span class="text-red-400"> *</span>
                                      </Show>
                                    </span>
                                    <Show
                                      when={option.type === 'enum' || option.type === 'bool'}
                                      fallback={
                                        <input
                                          type="text"
                                          class="mt-0.5 w-full rounded border border-bdr-subtle bg-surface-page px-2 py-1 font-mono text-xs text-heading focus-visible:ring-2 focus-visible:ring-cyan-400"
                                          placeholder={option.default ?? ''}
                                          value={state().overrides[option.key] ?? ''}
                                          data-testid={`option-${option.key}`}
                                          onInput={event =>
                                            vm.setOverride(option.key, event.currentTarget.value)
                                          }
                                        />
                                      }
                                    >
                                      <select
                                        class="mt-0.5 w-full rounded border border-bdr-subtle bg-surface-page px-2 py-1 text-xs text-heading focus-visible:ring-2 focus-visible:ring-cyan-400"
                                        value={state().overrides[option.key] ?? ''}
                                        data-testid={`option-${option.key}`}
                                        onChange={event =>
                                          vm.setOverride(option.key, event.currentTarget.value)
                                        }
                                      >
                                        <option value="">
                                          {option.default !== undefined
                                            ? `default (${option.default})`
                                            : 'unset'}
                                        </option>
                                        <For
                                          each={
                                            option.type === 'bool'
                                              ? ['true', 'false']
                                              : (option.enumValues ?? [])
                                          }
                                        >
                                          {value => <option value={value}>{value}</option>}
                                        </For>
                                      </select>
                                    </Show>
                                    <Show when={option.description}>
                                      <span class="mt-0.5 block text-[11px] text-muted">
                                        {option.description}
                                      </span>
                                    </Show>
                                  </label>
                                )}
                              </For>
                            </div>
                          </Section>
                        </Show>
                      </div>
                    </Show>

                    <Show when={state().tab === 'preview'}>
                      <div
                        role="tabpanel"
                        id="template-panel-preview"
                        aria-labelledby="template-tab-preview"
                        class="space-y-3"
                        data-testid="dry-run-preview"
                      >
                        <p class="text-xs text-secondary">
                          Dry run: nothing is written. This is the template's content with your
                          options applied; the exact configuration diff against an existing
                          workspace file is computed by <code class="font-mono">--dry-run</code> in
                          the checkout.
                        </p>
                        <Show when={preview()}>
                          {p => (
                            <>
                              <Show when={p().problems.length > 0}>
                                <ul
                                  class="space-y-0.5 text-xs text-red-400"
                                  role="alert"
                                  data-testid="preview-problems"
                                >
                                  <For each={p().problems}>{problem => <li>{problem}</li>}</For>
                                </ul>
                              </Show>
                              <Section title="Settings" testId="preview-settings">
                                <ul class="font-mono text-xs text-heading">
                                  <For each={p().settings}>
                                    {setting => (
                                      <li>
                                        {setting.key} = {setting.value}
                                        <Show when={setting.overridden}>
                                          <span class="text-cyan-300"> (overridden)</span>
                                        </Show>
                                      </li>
                                    )}
                                  </For>
                                </ul>
                              </Section>
                              <Section title="Directories to create" testId="preview-directories">
                                <ul class="font-mono text-xs text-heading">
                                  <For each={p().directories}>
                                    {d => (
                                      <li>
                                        {d.path}/{d.hasReadme ? ' + README.md if absent' : ''}
                                      </li>
                                    )}
                                  </For>
                                </ul>
                              </Section>
                              <Section title="Roles" testId="preview-roles">
                                <ul class="text-xs text-heading">
                                  <For each={p().roles}>
                                    {role => (
                                      <li>
                                        {role.id}: {role.grants.join(', ') || 'no grants'}
                                        <Show when={role.monthlySpendResolved !== undefined}>
                                          <span class="text-secondary">
                                            {' '}
                                            • spend {role.monthlySpendResolved}
                                            {/^\d+$/.test(role.monthlySpendResolved ?? '')
                                              ? ' USD/mo'
                                              : ''}
                                          </span>
                                        </Show>
                                      </li>
                                    )}
                                  </For>
                                </ul>
                              </Section>
                              <Section title="Escalation" testId="preview-escalation">
                                <ul class="font-mono text-xs text-heading">
                                  <For each={p().escalation}>
                                    {chain => (
                                      <li>
                                        {chain.category}: {chain.roles.join(' → ')}
                                      </li>
                                    )}
                                  </For>
                                </ul>
                              </Section>
                              <Section title="Schedules" testId="preview-schedules">
                                <ul class="text-xs text-heading">
                                  <For each={p().schedules}>
                                    {schedule => (
                                      <li>
                                        {schedule.id}{' '}
                                        <code class="font-mono">{schedule.cronResolved}</code> →{' '}
                                        {schedule.target}
                                      </li>
                                    )}
                                  </For>
                                  <For each={p().triggers}>
                                    {trigger => (
                                      <li>
                                        {trigger.id} <code class="font-mono">{trigger.source}</code>
                                      </li>
                                    )}
                                  </For>
                                </ul>
                              </Section>
                              <Section title="Practices" testId="preview-practices">
                                <p class="font-mono text-xs text-heading">
                                  {p().enabledPractices.join(', ') || 'none'}
                                </p>
                                <p class="text-[11px] text-muted">
                                  A practice whose Extension is not defined yet is recorded as a
                                  setup hint, not enabled.
                                </p>
                              </Section>
                              <Section title="Connectors" testId="preview-connectors">
                                <p class="font-mono text-xs text-heading">
                                  {p().connectors.length > 0
                                    ? p().connectors.join(', ')
                                    : 'none selected'}
                                </p>
                              </Section>
                            </>
                          )}
                        </Show>
                      </div>
                    </Show>
                  </>
                )}
              </Show>
            </div>
          </div>

          <footer class="space-y-2 border-t border-bdr-subtle px-4 py-3">
            <Show when={state().submitError}>
              <p class="text-sm text-red-400" role="alert" data-testid="template-submit-error">
                {state().submitError}
              </p>
            </Show>
            <div class="flex flex-wrap items-end gap-3">
              <label class="flex-1 text-xs text-secondary">
                Workspace name
                <input
                  type="text"
                  class="mt-0.5 block w-full rounded border border-bdr-subtle bg-surface-page px-2 py-1.5 text-sm text-heading focus-visible:ring-2 focus-visible:ring-cyan-400"
                  value={state().name}
                  data-testid="workspace-name"
                  onInput={event => vm.setName(event.currentTarget.value)}
                />
              </label>
              <button
                type="button"
                class="rounded border border-bdr-subtle px-4 py-1.5 text-sm text-secondary hover:text-heading focus-visible:ring-2 focus-visible:ring-cyan-400"
                onClick={() => props.onClose()}
              >
                Cancel
              </button>
              <button
                type="button"
                class="rounded bg-brand-primary px-4 py-1.5 text-sm font-medium text-black focus-visible:ring-2 focus-visible:ring-cyan-400 disabled:cursor-not-allowed disabled:opacity-50"
                disabled={state().submitting || blocked() !== undefined}
                title={blocked()}
                data-testid="template-submit"
                onClick={() => void vm.submit()}
              >
                {state().submitting ? 'Creating…' : 'Create workspace'}
              </button>
            </div>
            <Show when={blocked()}>
              <p class="text-xs text-muted" data-testid="template-submit-hint">
                {blocked()}
              </p>
            </Show>
          </footer>
        </Show>
      </div>
    </div>
  );
};
