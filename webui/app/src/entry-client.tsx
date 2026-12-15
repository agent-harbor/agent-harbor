/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// @refresh reload
import 'solid-devtools';
import { mount, StartClient } from '@solidjs/start/client';

import { setLocale } from '@agent-harbor/webui-shared/l10n';

import { appCatalogs } from './lib/l10n-catalogs';
import { applyWindowControls } from './lib/window-controls';

// The interface language the server rendered with (its `<html lang>`) and
// the same catalogs, so hydration renders the same text (specs/Localization.md
// § WebUI, "Server rendering"). App applies the saved choice once hydrated
// (lib/interface-language).
setLocale([document.documentElement.lang || 'en'], appCatalogs);

// The OS window controls' safe area (the desktop app on every OS: the
// controls overlay a corner of the window), before the first render, so the
// top bars never lay out under them.
applyWindowControls();

// SolidStart's mount hydrates the server-rendered application. Electron swaps
// this file for entry-client-csr.tsx during its static client build.
export default mount(() => <StartClient />, document.getElementById('app')!);
