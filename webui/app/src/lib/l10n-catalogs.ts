// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import type { Catalogs } from '@agent-harbor/webui-shared/l10n';
import { catalogs, reviews } from 'virtual:ah-l10n/catalogs';

/**
 * The compiled catalogs the app renders with (specs/Localization.md § WebUI),
 * from the l10n Vite plugin's providers (webui/app/app.config.ts). One object,
 * shared by App and the document shell, so a request's localizer is
 * negotiated once (localizerForRequest caches by headers and catalogs).
 */
export const appCatalogs: Catalogs = catalogs;

/**
 * Each translated locale's review status (its `_locale.toml`): the language
 * picker labels `machine` "beta" (§ Translation status and review).
 */
export const catalogReviews: Readonly<Record<string, 'machine' | 'native'>> = reviews;
