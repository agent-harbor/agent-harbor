/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The arena page's live services. The REST server serves no arena routes yet
 * (`apiClient.startArenaBattle` / `voteArenaBattle` have no handler in
 * crates/ah-rest-server), so these keep the page's behaviour as it was: a
 * started battle waits (no answers arrive) and a vote reveals placeholder
 * names with a ±16 rating change. Wiring them to the client is this module's
 * change alone once the routes exist.
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { ArenaServices } from './services';

export function createLiveArenaServices(): ArenaServices {
  return {
    startBattle: () => new Promise(() => {}),
    vote: async result => ({
      // Placeholders where the real model names (shown verbatim) will go.
      revealedModelA: format(t`Model A (revealed)`),
      revealedModelB: format(t`Model B (revealed)`),
      eloChangeA: result === 'model_a' ? 16 : result === 'model_b' ? -16 : 0,
      eloChangeB: result === 'model_b' ? 16 : result === 'model_a' ? -16 : 0,
    }),
  };
}
