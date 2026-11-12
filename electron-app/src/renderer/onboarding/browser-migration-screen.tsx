/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Step 7, "Browser Credential Migration (Optional, Skips Already-Synced
 * Sessions)" (User-Onboarding.md § GUI Step 7).
 *
 * Lists only the local browser profiles holding an AI session the vault does
 * not already provide, names the unsynced services that would migrate, and
 * notes the ones already synced. The wizard does not reach this step at all
 * when every local session is already synced (`step-plan.ts`). Migrating
 * calls `POST /api/onboard/migrate-cookies`, which copies only the unsynced
 * services and seals the managed profile into the vault.
 */

import { createSignal, For, Show } from 'solid-js';
import type { BrowserProfileBody } from '../../main/onboarding-wizard/wizard-state';
import {
  browserProfilesToOffer,
  migrationRequestPaths,
  syncedServicesNote,
} from '../../main/onboarding-wizard/vault-sync-steps';

interface BrowserMigrationScreenProps {
  profiles: BrowserProfileBody[];
  onNext: () => void;
  onBack: () => void;
  onRefresh: () => Promise<void>;
}

export const BrowserMigrationScreen = (props: BrowserMigrationScreenProps) => {
  // Taken once, when the step opens: after a migration the re-read profiles
  // report the migrated services as synced, and the list the user chose from
  // must not empty itself under the result it produced.
  const initialOffers = browserProfilesToOffer(props.profiles);
  const offers = () => initialOffers;
  // Nothing is chosen up front, as in the TUI's browser step: copying cookies
  // out of a personal browser is something the user opts into per profile.
  const [chosen, setChosen] = createSignal<Set<string>>(new Set());
  const [migrating, setMigrating] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [summary, setSummary] = createSignal<string | null>(null);

  const toggle = (path: string) => {
    const next = new Set(chosen());
    if (next.has(path)) next.delete(path);
    else next.add(path);
    setChosen(next);
  };

  const migrate = async () => {
    const paths = migrationRequestPaths(offers(), chosen());
    if (paths.length === 0) return;
    setMigrating(true);
    setError(null);
    try {
      const result = await (window as any).electron.wizardMigrateCookies(paths);
      if (!result?.success) {
        setError(result?.error || 'Failed to migrate browser sessions');
        return;
      }
      const results: Array<{ cookies_written: number; warnings: string[] }> =
        result.result?.results ?? [];
      const written = results.reduce((sum, r) => sum + (r.cookies_written ?? 0), 0);
      const warnings = results.flatMap(r => r.warnings ?? []);
      setSummary(
        `Migrated ${written} ${written === 1 ? 'cookie' : 'cookies'}.` +
          (warnings.length > 0 ? ` ${warnings.join(' ')}` : ''),
      );
      await props.onRefresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setMigrating(false);
    }
  };

  return (
    <div class="screen browser-migration-screen" data-testid="browser-migration-screen">
      <h2 style="font-size: 20px; font-weight: 600; margin-bottom: 16px;">
        Import browser sessions
      </h2>
      <p style="margin-bottom: 16px; color: #4a5568; line-height: 1.6;">
        Copy your AI service sessions from these browsers into Agent Harbor's browser profile, so
        your agents can use them. Sessions already synced from your vault are skipped.
      </p>

      <ul class="checkbox-list" style="margin-bottom: 16px;">
        <For each={offers()}>
          {offer => (
            <li
              class="checkbox-item"
              data-testid={`browser-profile-${offer.profile.browser_name}-${offer.profile.profile_name}`}
            >
              <input
                type="checkbox"
                id={`browser-${offer.profile.profile_path}`}
                checked={chosen().has(offer.profile.profile_path)}
                disabled={migrating() || summary() !== null}
                onChange={() => toggle(offer.profile.profile_path)}
              />
              <label for={`browser-${offer.profile.profile_path}`} class="agent-name">
                {offer.label}
              </label>
              <span class="agent-status" data-testid="browser-unsynced-services">
                {offer.unsynced.join(', ')}
              </span>
              <Show when={syncedServicesNote(offer)}>
                <span class="agent-status status-synced" data-testid="browser-synced-note">
                  {syncedServicesNote(offer)}
                </span>
              </Show>
            </li>
          )}
        </For>
      </ul>

      <Show when={error()}>
        <p class="screen-error" data-testid="browser-migration-error">
          {error()}
        </p>
      </Show>
      <Show when={summary()}>
        <p class="screen-note" data-testid="browser-migration-summary">
          {summary()}
        </p>
      </Show>

      <div class="wizard-footer">
        <button type="button" class="btn-secondary" onClick={props.onBack} disabled={migrating()}>
          Back
        </button>
        <Show
          when={summary() === null}
          fallback={
            <button
              type="button"
              class="btn-primary"
              onClick={props.onNext}
              data-testid="browser-migration-continue"
            >
              Continue
            </button>
          }
        >
          <button
            type="button"
            class="btn-secondary"
            onClick={props.onNext}
            disabled={migrating()}
            data-testid="browser-migration-skip"
          >
            Skip
          </button>
          <button
            type="button"
            class="btn-primary"
            onClick={migrate}
            disabled={migrating() || chosen().size === 0}
            data-testid="browser-migration-migrate"
          >
            {migrating() ? 'Migrating…' : 'Migrate selected'}
          </button>
        </Show>
      </div>
    </div>
  );
};
