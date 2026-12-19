/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TelemetryBadgePanel component (Public-Telemetry-Badges M5).
 *
 * Renders Settings → Public Badge: the badge form (enabled, handle, default
 * window and theme, forge-verified pull requests, the nine category opt-ins),
 * the live dark and light previews of the SAVED badge, the README embed
 * snippet with its copy button, and the included-organizations list with
 * hide/show controls (`specs/Public-Telemetry-Badges.md` § "Privacy & Opt-In
 * Controls", § "Badge Scope Across Organizations").
 *
 * Pure view: every derived value (snippet, preview paths, organization
 * statuses, the PUT body) comes from the `telemetry-badge-vm` ViewModel; the
 * REST calls and the clipboard belong to the host that mounts this panel.
 * Elements carry `data-testid` attributes for tests (see `webui/AGENTS.md`:
 * data attributes, not semantic classes).
 */

import { For, Show } from 'solid-js';

import { format, t } from '../../l10n';

import type {
  BadgeTheme,
  BadgeWindow,
  TelemetryBadgeConfigResponse,
} from '../../services/telemetry-badge-client.js';
import {
  BADGE_THEMES,
  BADGE_WINDOWS,
  organizationRows,
  orgStatusLabel,
  savedBadgePreviews,
  savedEmbedSnippet,
  themeLabel,
  toggleHiddenOrg,
  VISIBILITY_CATEGORIES,
  windowLabel,
  withVisibility,
  type BadgeErrorView,
  type TelemetryBadgeDraft,
} from '../../viewmodel/telemetry-badge-vm.js';

/** The copy button's lifecycle. */
export type BadgeCopyState =
  | { phase: 'idle' }
  | { phase: 'copied' }
  | { phase: 'failed'; message: string };

export interface TelemetryBadgePanelProps {
  /** The stored settings (the last read or save), or null before the first read. */
  saved: TelemetryBadgeConfigResponse | null;
  /** The form state, or null before the first read. */
  draft: TelemetryBadgeDraft | null;
  /** Why the settings could not be read, or null. */
  loadError: BadgeErrorView | null;
  /** A save is in flight. */
  saving: boolean;
  /** Why the latest save was refused, or null. */
  saveError: BadgeErrorView | null;
  /** The latest save succeeded (cleared by the next edit). */
  savedNotice: boolean;
  /** The copy button's state. */
  copy: BadgeCopyState;
  /** The origin the viewer reached the WebUI at: the snippet's fallback origin. */
  fallbackOrigin: string;
  /** The user edited the form. */
  onDraftChange: (draft: TelemetryBadgeDraft) => void;
  /** Save the draft. */
  onSave: () => void;
  /** Copy `snippet` to the clipboard. */
  onCopy: (snippet: string) => void;
}

const card = 'rounded-xl border border-bdr bg-surface-overlay p-4';
const heading = 'mb-3 text-sm font-semibold text-heading';
const note = 'text-xs text-secondary';
const field =
  'rounded-lg border border-bdr bg-surface-hover px-3 py-2 text-sm text-primary focus:border-brand/50 focus-ring focus:outline-none';
const smallButton =
  'shrink-0 cursor-pointer rounded-lg border border-bdr px-3 py-1 text-xs text-primary transition-colors hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50';

function ErrorNotice(props: { error: BadgeErrorView; testId: string }) {
  return (
    <div
      class="rounded-lg border border-status-error/40 bg-status-error/10 p-3 text-sm"
      role="alert"
      data-testid={props.testId}
      data-status={props.error.status ?? 'network'}
    >
      <p class="font-medium text-status-error">{props.error.title}</p>
      <p class="mt-1 text-primary" data-testid={`${props.testId}-message`}>
        {props.error.message}
      </p>
    </div>
  );
}

function Toggle(props: {
  label: string;
  checked: boolean;
  testId: string;
  onChange: (checked: boolean) => void;
  note?: string | undefined;
}) {
  return (
    <label class="flex cursor-pointer items-start gap-3">
      <input
        type="checkbox"
        class="mt-0.5 cursor-pointer"
        checked={props.checked}
        data-testid={props.testId}
        onChange={event => props.onChange(event.currentTarget.checked)}
      />
      <span>
        <span class="text-sm text-primary">{props.label}</span>
        <Show when={props.note}>
          {text => (
            <span class={`block ${note}`} data-testid={`${props.testId}-note`}>
              {text()}
            </span>
          )}
        </Show>
      </span>
    </label>
  );
}

export const TelemetryBadgePanel = (props: TelemetryBadgePanelProps) => {
  const edit = (change: Partial<TelemetryBadgeDraft>) => {
    const draft = props.draft;
    if (draft) props.onDraftChange({ ...draft, ...change });
  };

  return (
    <div class="max-w-4xl space-y-6" data-testid="telemetry-badge">
      <div>
        <h2 class="text-lg font-bold text-heading">{format(t`Public Badge`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(
            t`Publish a badge of your Agent Harbor activity for a GitHub README. It is off by default, and each category stays private until you turn it on.`,
          )}
        </p>
      </div>

      <Show when={props.loadError}>
        {error => <ErrorNotice error={error()} testId="telemetry-badge-load-error" />}
      </Show>

      <Show
        when={props.saved && props.draft ? { saved: props.saved, draft: props.draft } : null}
        fallback={
          <Show when={!props.loadError}>
            <p class="text-sm text-muted" data-testid="telemetry-badge-loading">
              {format(t`Loading badge settings…`)}
            </p>
          </Show>
        }
      >
        {state => {
          const saved = () => state().saved;
          const draft = () => state().draft;
          const snippet = () => savedEmbedSnippet(saved(), props.fallbackOrigin);
          const previews = () => savedBadgePreviews(saved());
          const orgRows = () => organizationRows(saved().organizations, draft());

          return (
            <>
              {/* Badge settings form */}
              <section class={card} data-testid="telemetry-badge-form">
                <h3 class={heading}>{format(t`Badge`)}</h3>
                <div class="space-y-4">
                  <Toggle
                    label={format(t`Publish my badge`)}
                    checked={draft().enabled}
                    testId="telemetry-badge-enabled"
                    onChange={enabled => edit({ enabled })}
                  />

                  <div class="grid gap-4 sm:grid-cols-3">
                    <label class="flex flex-col gap-1">
                      <span class={note}>{format(t`Handle`)}</span>
                      <input
                        type="text"
                        class={field}
                        value={draft().handle}
                        placeholder={format(
                          t({
                            comment:
                              'an example GitHub handle: lower-case letters, digits and hyphens, no spaces',
                          })`your-handle`,
                        )}
                        dir="ltr"
                        autocomplete="off"
                        spellcheck={false}
                        maxLength={39}
                        data-testid="telemetry-badge-handle"
                        onInput={event => edit({ handle: event.currentTarget.value })}
                      />
                    </label>
                    <label class="flex flex-col gap-1">
                      <span class={note}>{format(t`Default window`)}</span>
                      <select
                        class={`${field} cursor-pointer`}
                        value={draft().default_window}
                        data-testid="telemetry-badge-window"
                        onChange={event =>
                          edit({ default_window: event.currentTarget.value as BadgeWindow })
                        }
                      >
                        <For each={BADGE_WINDOWS}>
                          {window => <option value={window}>{windowLabel(window)}</option>}
                        </For>
                      </select>
                    </label>
                    <label class="flex flex-col gap-1">
                      <span class={note}>{format(t`Default theme`)}</span>
                      <select
                        class={`${field} cursor-pointer`}
                        value={draft().default_theme}
                        data-testid="telemetry-badge-theme"
                        onChange={event =>
                          edit({ default_theme: event.currentTarget.value as BadgeTheme })
                        }
                      >
                        <For each={BADGE_THEMES}>
                          {theme => <option value={theme}>{themeLabel(theme)}</option>}
                        </For>
                      </select>
                    </label>
                  </div>

                  <Toggle
                    label={format(t`Count only forge-verified pull requests`)}
                    checked={draft().require_forge_verified_commits}
                    testId="telemetry-badge-forge-verified"
                    note={format(
                      t`Pull requests a forge webhook did not confirm merged count nowhere on the badge.`,
                    )}
                    onChange={value => edit({ require_forge_verified_commits: value })}
                  />

                  <fieldset data-testid="telemetry-badge-categories">
                    <legend class={`mb-2 ${note}`}>{format(t`Show on the badge`)}</legend>
                    <div class="grid gap-2 sm:grid-cols-2">
                      <For each={VISIBILITY_CATEGORIES}>
                        {category => (
                          <Toggle
                            label={category.label}
                            checked={draft().visibility[category.key]}
                            testId={`telemetry-badge-category-${category.key}`}
                            note={category.note}
                            onChange={value =>
                              props.onDraftChange(withVisibility(draft(), category.key, value))
                            }
                          />
                        )}
                      </For>
                    </div>
                  </fieldset>

                  <div class="flex items-center gap-3">
                    <button
                      type="button"
                      class="btn btn-primary"
                      disabled={props.saving}
                      aria-busy={props.saving}
                      data-testid="telemetry-badge-save"
                      onClick={() => props.onSave()}
                    >
                      {props.saving ? format(t`Saving…`) : format(t({ ctx: 'verb' })`Save`)}
                    </button>
                    <Show when={props.savedNotice}>
                      <span class="text-sm text-status-success" data-testid="telemetry-badge-saved">
                        {format(t({ ctx: 'save status' })`Saved`)}
                      </span>
                    </Show>
                  </div>
                  <Show when={props.saveError}>
                    {error => <ErrorNotice error={error()} testId="telemetry-badge-save-error" />}
                  </Show>
                </div>
              </section>

              {/* Live preview of the saved badge */}
              <section class={card} data-testid="telemetry-badge-preview">
                <h3 class={heading}>{format(t({ ctx: 'noun' })`Preview`)}</h3>
                <Show
                  when={previews()}
                  fallback={
                    <p class={note} data-testid="telemetry-badge-preview-disabled">
                      {format(
                        t`The preview appears once the badge is enabled and saved; a disabled badge serves only the "unavailable" card.`,
                      )}
                    </p>
                  }
                >
                  {paths => (
                    <div class="space-y-3">
                      <img
                        class="w-full max-w-3xl"
                        src={paths().dark}
                        alt={format(t`Your badge, dark theme`)}
                        data-testid="telemetry-badge-preview-dark"
                      />
                      <img
                        class="w-full max-w-3xl"
                        src={paths().light}
                        alt={format(t`Your badge, light theme`)}
                        data-testid="telemetry-badge-preview-light"
                      />
                    </div>
                  )}
                </Show>
              </section>

              {/* README embed snippet */}
              <section class={card} data-testid="telemetry-badge-embed">
                <h3 class={heading}>{format(t`Embed in a README`)}</h3>
                <Show
                  when={snippet()}
                  fallback={
                    <p class={note} data-testid="telemetry-badge-snippet-missing">
                      {format(t`Choose a handle and save to get the embed snippet.`)}
                    </p>
                  }
                >
                  {text => (
                    <div class="space-y-2">
                      <pre
                        class="overflow-x-auto rounded-lg border border-bdr bg-surface-hover p-3 font-mono text-xs text-primary"
                        dir="ltr"
                        data-testid="telemetry-badge-snippet"
                      >
                        {text()}
                      </pre>
                      <div class="flex items-center gap-3">
                        <button
                          type="button"
                          class={smallButton}
                          data-testid="telemetry-badge-copy"
                          onClick={() => props.onCopy(text())}
                        >
                          {format(t({ ctx: 'verb' })`Copy`)}
                        </button>
                        <Show when={props.copy.phase === 'copied'}>
                          <span
                            class="text-xs text-status-success"
                            data-testid="telemetry-badge-copied"
                          >
                            {format(t`Copied`)}
                          </span>
                        </Show>
                        <Show when={props.copy.phase === 'failed' ? props.copy.message : null}>
                          {message => (
                            <span
                              class="text-xs text-status-error"
                              role="alert"
                              data-testid="telemetry-badge-copy-error"
                            >
                              {message()}
                            </span>
                          )}
                        </Show>
                      </div>
                    </div>
                  )}
                </Show>
              </section>

              {/* Included organizations */}
              <section class={card} data-testid="telemetry-badge-orgs">
                <h3 class={heading}>{format(t`Included organizations`)}</h3>
                <p class={`mb-3 ${note}`}>
                  {format(
                    t`Your badge counts your sessions in every organization listed here unless you hide it or the organization opted out. Changes apply when you save.`,
                  )}
                </p>
                <Show
                  when={orgRows().length > 0}
                  fallback={
                    <p class={note} data-testid="telemetry-badge-orgs-empty">
                      {format(t`No organization has sessions of yours yet.`)}
                    </p>
                  }
                >
                  <ul class="divide-y divide-bdr">
                    <For each={orgRows()}>
                      {row => (
                        <li
                          class="flex items-center justify-between gap-3 py-2"
                          data-testid="telemetry-badge-org"
                          data-org-id={row.orgId}
                          data-status={row.status}
                          data-former-member={row.formerMember ? 'true' : 'false'}
                        >
                          <div class="min-w-0">
                            <p class="font-mono text-sm break-all text-primary" dir="ltr">
                              {row.orgId}
                            </p>
                            <p class={note} data-testid="telemetry-badge-org-status">
                              {orgStatusLabel(row.status)}
                            </p>
                            <Show when={row.formerMember}>
                              <p class={note} data-testid="telemetry-badge-org-former-note">
                                {format(
                                  t`You are no longer a member of this organization. Your sessions there still count unless you hide it or it opts out.`,
                                )}
                              </p>
                            </Show>
                            <Show when={!row.actionEnabled}>
                              <p class={note} data-testid="telemetry-badge-org-opted-out-note">
                                {format(
                                  t`This organization opted out of badges, so its sessions never count on any badge.`,
                                )}
                              </p>
                            </Show>
                          </div>
                          <button
                            type="button"
                            class={smallButton}
                            disabled={!row.actionEnabled}
                            title={
                              row.actionEnabled
                                ? undefined
                                : format(
                                    t`The organization opted out of badges; it cannot be shown.`,
                                  )
                            }
                            data-testid="telemetry-badge-org-toggle"
                            data-action={row.action}
                            onClick={() =>
                              props.onDraftChange(
                                toggleHiddenOrg(draft(), saved().organizations, row.orgId),
                              )
                            }
                          >
                            {row.action === 'hide'
                              ? format(t({ ctx: 'verb' })`Hide`)
                              : format(t({ ctx: 'verb' })`Show`)}
                          </button>
                        </li>
                      )}
                    </For>
                  </ul>
                </Show>
              </section>
            </>
          );
        }}
      </Show>
    </div>
  );
};
