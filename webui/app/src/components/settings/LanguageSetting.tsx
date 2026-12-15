/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → General → Language (specs/Localization.md § WebUI, "Language
 * picker"): browser language or one the build has a catalog for, each named
 * in its own language. A machine-translated language is labelled "beta"
 * (§ Translation status and review), and while one is shown a note links to
 * where translation problems are reported.
 */

import { For, Show } from 'solid-js';

import { currentLocalizer, format, t } from '@agent-harbor/webui-shared/l10n';

import {
  localeSetting,
  nativeLanguageName,
  offeredLocales,
  setLocaleSetting,
  TRANSLATION_FEEDBACK_URL,
} from '../../lib/interface-language';

export function LanguageSetting() {
  const offered = offeredLocales();
  // A tag chosen on another device that this build has no catalog for stays
  // selectable, so the select shows the setting as it is.
  const options = () => {
    const current = localeSetting();
    return current === 'auto' || offered.some(o => o.tag === current)
      ? offered
      : [...offered, { tag: current, beta: false }];
  };
  const label = (tag: string, beta: boolean) => {
    const name = nativeLanguageName(tag);
    return beta
      ? format(
          t({
            comment:
              'name: a language named in its own language, such as Deutsch; beta means machine-translated',
          })`${name} (beta)`,
        )
      : name;
  };
  const shownIsBeta = () => offered.some(o => o.beta && o.tag === currentLocalizer().locale);

  return (
    <div class="flex flex-col items-end gap-1">
      <select
        aria-label={format(t({ ctx: 'interface language' })`Language`)}
        data-testid="settings-language"
        onChange={event => setLocaleSetting(event.currentTarget.value)}
      >
        {/* `selected` on each option, not `value` on the select: the options
            render after the select's props are set. */}
        <option value="auto" selected={localeSetting() === 'auto'}>
          {format(t`Browser language`)}
        </option>
        <For each={options()}>
          {o => (
            <option value={o.tag} lang={o.tag} selected={localeSetting() === o.tag}>
              {label(o.tag, o.beta)}
            </option>
          )}
        </For>
      </select>
      <Show when={shownIsBeta()}>
        <p class="text-xs text-secondary" data-testid="settings-language-beta">
          {format(t`Machine-translated.`)}{' '}
          <a
            class="underline"
            href={TRANSLATION_FEEDBACK_URL}
            target="_blank"
            rel="noreferrer"
            data-testid="settings-language-feedback"
          >
            {format(t`Report a translation problem`)}
          </a>
        </p>
      </Show>
    </div>
  );
}
