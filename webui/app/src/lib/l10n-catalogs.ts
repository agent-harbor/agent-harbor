// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import type { Catalogs } from '@agent-harbor/webui-shared/l10n';

/**
 * The compiled catalogs the app renders with (specs/Localization.md § WebUI).
 * Empty until catalog loading lands with the language picker (L10N.T6), so
 * every locale renders English. One object, shared by App and the document
 * shell, so a request's localizer is negotiated once (localizerForRequest
 * caches by headers and catalogs).
 */
export const appCatalogs: Catalogs = {};
