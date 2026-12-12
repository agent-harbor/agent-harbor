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
import { Modal } from '@agent-harbor/webui-shared/components/common/Modal';
import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';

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
    class="w-full rounded-lg border p-3 text-start transition-colors focus-ring"
    classList={{
      'border-brand bg-brand-primary/10': props.selected,
      'border-bdr-subtle hover:bg-surface-hover/50': !props.selected,
    }}
    aria-pressed={props.selected}
    data-testid={`template-card-${props.template.name}`}
    onClick={() => props.onSelect()}
  >
    {/* The template's title, name and description are the server's catalog text. */}
    <span class="block font-medium text-heading" dir="auto">
      {props.template.title ?? props.template.name}
    </span>
    <span class="block font-mono text-[11px] text-muted" dir="ltr">
      {props.template.name}
    </span>
    <span class="mt-1 block text-xs text-secondary" dir="auto">
      {props.template.description}
    </span>
    <span class="mt-2 flex flex-wrap gap-1 text-[10px] text-secondary">
      <span class="rounded bg-surface-hover px-1.5 py-0.5">
        {(() => {
          const count = props.template.roles.length;
          return format(tn('{$count} role', '{$count} roles', { count }));
        })()}
      </span>
      <span class="rounded bg-surface-hover px-1.5 py-0.5">
        {(() => {
          const count = props.template.schedules.length + props.template.triggers.length;
          return format(tn('{$count} heartbeat', '{$count} heartbeats', { count }));
        })()}
      </span>
      <span class="rounded bg-surface-hover px-1.5 py-0.5">
        {(() => {
          const count = props.template.directories.length;
          return format(tn('{$count} directory', '{$count} directories', { count }));
        })()}
      </span>
    </span>
  </button>
);

const Section = (props: { title: Msg; testId: string; children: any }) => (
  <section class="space-y-1" data-testid={props.testId}>
    <h4 class="text-xs font-semibold uppercase tracking-wider text-secondary">
      {format(props.title)}
    </h4>
    {props.children}
  </section>
);

export const WorkspaceTemplatePicker = (props: WorkspaceTemplatePickerProps) => {
  const vm = new TemplatePickerVM({
    loadTemplates: props.loadTemplates,
    submit: props.onSubmit,
  });
  const [state, setState] = createSignal(vm.getState());

  onMount(() => {
    const unsubscribe = vm.subscribe(setState);
    onCleanup(unsubscribe);
    void vm.load();
  });

  const template = () => state().templates.find(entry => entry.name === state().selected);
  // `state()` is read first so the view-model getters below re-run on every change.
  const preview = () => (state(), vm.preview());
  const blocked = () => (state(), vm.submitBlockedReason());

  return (
    <Modal
      title={format(t`New Workspace`)}
      onClose={() => props.onClose()}
      size="xl"
      testId="template-picker"
      closeTestId="template-picker-close"
      bodyClass="flex flex-col"
    >
      <Show
        when={!state().result}
        fallback={
          <div class="space-y-3 p-4" data-testid="template-picker-result">
            <p class="text-sm text-heading" role="status">
              {state().result?.notice ?? format(t`Request handled.`)}
            </p>
            <Show when={!state().result?.applied}>
              <p class="text-xs text-secondary">
                {format(t`Apply the template in a checkout with:`)}
              </p>
              <pre
                dir="ltr"
                class="overflow-x-auto rounded bg-surface-hover p-2 font-mono text-xs text-heading"
              >
                {state().result?.request.command}
              </pre>
            </Show>
            <button type="button" class="btn btn-primary" onClick={() => props.onClose()}>
              {format(t`Done`)}
            </button>
          </div>
        }
      >
        <div class="grid min-h-0 flex-1 gap-0 overflow-hidden md:grid-cols-[20rem_1fr]">
          <div class="space-y-4 overflow-y-auto border-b border-bdr-subtle p-4 md:border-b-0 md:border-e">
            <Show when={state().loading}>
              <p class="text-sm text-secondary" data-testid="templates-loading">
                {format(t`Loading templates…`)}
              </p>
            </Show>
            <Show when={state().loadError}>
              <p class="text-sm text-status-error-text" role="alert" data-testid="templates-error">
                {(() => {
                  // The loader's error: the server's or the network's own text.
                  const error = state().loadError;
                  return format(
                    t({
                      comment: 'error: why the server or the network refused the request',
                    })`Templates could not be loaded: ${error}`,
                  );
                })()}
              </p>
            </Show>
            <Show when={!state().loading && !state().loadError && state().templates.length === 0}>
              <p class="text-sm text-secondary" data-testid="templates-empty">
                {format(t`The server offers no workspace templates.`)}
              </p>
            </Show>
            <Show when={state().problems.length > 0}>
              <ul
                class="space-y-1 text-xs text-status-waiting-text"
                data-testid="templates-problems"
              >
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
                <p class="text-sm text-secondary">
                  {format(t`Choose a template to see what it sets up.`)}
                </p>
              }
            >
              {selected => (
                <>
                  <div>
                    <h3 class="text-base font-semibold text-heading" dir="auto">
                      {selected().title ?? selected().name}
                    </h3>
                    <p class="text-sm text-secondary" dir="auto">
                      {selected().description}
                    </p>
                  </div>

                  <div role="tablist" aria-label={format(t`Template detail`)} class="flex gap-1">
                    <For
                      each={
                        [
                          ['overview', t`Overview`],
                          ['preview', t`Dry-run preview`],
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
                          class="rounded-t border-b-2 px-3 py-1 text-sm focus-ring"
                          classList={{
                            'border-brand text-heading': state().tab === tab,
                            'border-transparent text-secondary hover:text-heading':
                              state().tab !== tab,
                          }}
                          onClick={() => vm.setTab(tab)}
                        >
                          {format(label)}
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
                      <Section title={t`Directories`} testId="detail-directories">
                        <ul class="font-mono text-xs text-heading" dir="ltr">
                          <For each={selected().directories}>{d => <li>{d.path}/</li>}</For>
                        </ul>
                      </Section>
                      <Section title={t`Roles`} testId="detail-roles">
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
                      <Section title={t`Schedules`} testId="detail-schedules">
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
                      <Section
                        title={t({
                          comment: '--with is a command-line flag; keep it',
                        })`Connectors (--with)`}
                        testId="detail-connectors"
                      >
                        <Show
                          when={selected().recommendedConnectors.length > 0}
                          fallback={
                            <p class="text-xs text-secondary">
                              {format(t`This template recommends none.`)}
                            </p>
                          }
                        >
                          <ul class="flex flex-wrap gap-1">
                            <For each={selected().recommendedConnectors}>
                              {connector => (
                                <li>
                                  <button
                                    type="button"
                                    class="rounded-full border px-2 py-0.5 font-mono text-xs focus-ring"
                                    classList={{
                                      'border-brand bg-brand-primary/20 text-brand':
                                        state().connectors.includes(connector),
                                      'border-bdr-subtle text-secondary hover:text-heading':
                                        !state().connectors.includes(connector),
                                    }}
                                    aria-pressed={state().connectors.includes(connector)}
                                    data-testid={`connector-chip-${connector}`}
                                    dir="ltr"
                                    onClick={() => vm.toggleConnector(connector)}
                                  >
                                    {/* The command-line flag: never translated. */}
                                    {format(verbatim(`--with ${connector}`))}
                                  </button>
                                </li>
                              )}
                            </For>
                          </ul>
                        </Show>
                      </Section>
                      <Show when={selected().options.length > 0}>
                        <Section
                          title={t({
                            comment: '--set is a command-line flag; keep it',
                          })`Options (--set)`}
                          testId="detail-options"
                        >
                          <div class="grid gap-2 sm:grid-cols-2">
                            <For each={selected().options}>
                              {option => (
                                <label class="block text-xs text-secondary">
                                  <span class="block">
                                    {option.label ?? option.key}
                                    <Show when={option.required}>
                                      <span class="text-status-error-text"> *</span>
                                    </Show>
                                  </span>
                                  <Show
                                    when={option.type === 'enum' || option.type === 'bool'}
                                    fallback={
                                      <input
                                        type="text"
                                        class="mt-0.5 w-full rounded border border-bdr-subtle bg-surface-page px-2 py-1 font-mono text-xs text-heading focus-ring"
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
                                      class="mt-0.5 w-full rounded border border-bdr-subtle bg-surface-page px-2 py-1 text-xs text-heading focus-ring"
                                      value={state().overrides[option.key] ?? ''}
                                      data-testid={`option-${option.key}`}
                                      onChange={event =>
                                        vm.setOverride(option.key, event.currentTarget.value)
                                      }
                                    >
                                      <option value="">
                                        {(() => {
                                          // The option's default value, as the template declares it.
                                          const value = option.default;
                                          return value !== undefined
                                            ? format(
                                                t({
                                                  comment: 'value: the option’s default value',
                                                })`default (${value})`,
                                              )
                                            : format(
                                                t({
                                                  comment: 'An option with no value set',
                                                })`unset`,
                                              );
                                        })()}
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
                        {format(
                          t({
                            comment: '--dry-run is a command-line flag; keep it',
                          })`Dry run: nothing is written. This is the template's content with your options applied; the exact configuration diff against an existing workspace file is computed by --dry-run in the checkout.`,
                        )}
                      </p>
                      <Show when={preview()}>
                        {p => (
                          <>
                            <Show when={p().problems.length > 0}>
                              <ul
                                class="space-y-0.5 text-xs text-status-error-text"
                                role="alert"
                                data-testid="preview-problems"
                              >
                                <For each={p().problems}>{problem => <li>{problem}</li>}</For>
                              </ul>
                            </Show>
                            <Section title={t`Settings`} testId="preview-settings">
                              <ul class="font-mono text-xs text-heading" dir="ltr">
                                <For each={p().settings}>
                                  {setting => (
                                    <li>
                                      {setting.key} = {setting.value}
                                      <Show when={setting.overridden}>
                                        <span class="text-brand">
                                          {' '}
                                          {format(
                                            t({
                                              comment: 'A setting whose value the operator changed',
                                            })`(overridden)`,
                                          )}
                                        </span>
                                      </Show>
                                    </li>
                                  )}
                                </For>
                              </ul>
                            </Section>
                            <Section title={t`Directories to create`} testId="preview-directories">
                              <ul class="font-mono text-xs text-heading" dir="ltr">
                                <For each={p().directories}>
                                  {d => (
                                    <li>
                                      {d.path}/
                                      {d.hasReadme
                                        ? ` ${format(t({ comment: 'Also creates a README.md file in the directory when it has none' })`+ README.md if absent`)}`
                                        : ''}
                                    </li>
                                  )}
                                </For>
                              </ul>
                            </Section>
                            <Section title={t`Roles`} testId="preview-roles">
                              <ul class="text-xs text-heading">
                                <For each={p().roles}>
                                  {role => (
                                    <li>
                                      {role.id}: {role.grants.join(', ') || format(t`no grants`)}
                                      <Show when={role.monthlySpendResolved !== undefined}>
                                        <span class="text-secondary">
                                          {' '}
                                          {(() => {
                                            // The role's resolved monthly spend cap; a bare
                                            // number is in US dollars.
                                            const amount = role.monthlySpendResolved;
                                            return /^\d+$/.test(amount ?? '')
                                              ? format(
                                                  t({
                                                    comment:
                                                      'amount: a monthly spend cap in US dollars',
                                                  })`• spend ${amount} USD/mo`,
                                                )
                                              : format(
                                                  t({
                                                    comment:
                                                      'amount: a monthly spend cap with its own unit',
                                                  })`• spend ${amount}`,
                                                );
                                          })()}
                                        </span>
                                      </Show>
                                    </li>
                                  )}
                                </For>
                              </ul>
                            </Section>
                            <Section title={t`Escalation`} testId="preview-escalation">
                              <ul class="font-mono text-xs text-heading" dir="ltr">
                                <For each={p().escalation}>
                                  {chain => (
                                    <li>
                                      {chain.category}: {chain.roles.join(' → ')}
                                    </li>
                                  )}
                                </For>
                              </ul>
                            </Section>
                            <Section title={t`Schedules`} testId="preview-schedules">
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
                            <Section title={t`Practices`} testId="preview-practices">
                              <p class="font-mono text-xs text-heading">
                                {p().enabledPractices.join(', ') ||
                                  format(t({ comment: 'No practices are enabled' })`none`)}
                              </p>
                              <p class="text-[11px] text-muted">
                                {format(
                                  t`A practice whose Extension is not defined yet is recorded as a setup hint, not enabled.`,
                                )}
                              </p>
                            </Section>
                            <Section title={t`Connectors`} testId="preview-connectors">
                              <p class="font-mono text-xs text-heading">
                                {p().connectors.length > 0
                                  ? p().connectors.join(', ')
                                  : format(t`none selected`)}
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

        <footer class="space-y-2 border-t border-bdr px-5 py-3">
          <Show when={state().submitError}>
            <p class="text-sm text-status-error" role="alert" data-testid="template-submit-error">
              {state().submitError}
            </p>
          </Show>
          <div class="flex flex-wrap items-end gap-3">
            <label class="flex-1 text-xs text-secondary">
              {format(t`Workspace name`)}
              <input
                type="text"
                class="mt-0.5 block w-full rounded-md border border-bdr-interactive bg-surface-input px-3 py-1.5 text-sm text-heading focus:border-brand-primary focus:outline-none focus-ring"
                value={state().name}
                data-testid="workspace-name"
                onInput={event => vm.setName(event.currentTarget.value)}
              />
            </label>
            <button type="button" class="btn btn-secondary" onClick={() => props.onClose()}>
              {format(t`Cancel`)}
            </button>
            <button
              type="button"
              class="btn btn-primary"
              disabled={state().submitting || blocked() !== undefined}
              title={blocked()}
              data-testid="template-submit"
              onClick={() => void vm.submit()}
            >
              {state().submitting ? format(t`Creating…`) : format(t`Create workspace`)}
            </button>
          </div>
          <Show when={blocked()}>
            <p class="text-xs text-muted" data-testid="template-submit-hint">
              {blocked()}
            </p>
          </Show>
        </footer>
      </Show>
    </Modal>
  );
};
