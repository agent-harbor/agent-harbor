/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Router } from '@solidjs/router';
import { FileRoutes } from '@solidjs/start/router';
import { MetaProvider, Title, Meta } from '@solidjs/meta';
import { isServer, getRequestEvent } from 'solid-js/web';
import { Suspense, onCleanup, onMount } from 'solid-js';
import type { Accessor } from 'solid-js';

import {
  defaultLocalizer,
  format,
  L10nProvider,
  type Localizer,
  localizerForRequest,
  t,
  verbatim,
} from '@agent-harbor/webui-shared/l10n';

import { AppErrorBoundary } from './components/common/AppErrorBoundary';
import { PlatformProvider } from './contexts/PlatformContext';
import { ThemeProvider } from './contexts/ThemeContext';
import { apiClient } from './lib/api';
import { appCatalogs } from './lib/l10n-catalogs';
import { startAppAttentionReporter } from './lib/attention-startup';
import { createLiveThemePreferenceService } from './lib/theme-account-sync';
import { createLiveMotionPreferenceServices } from './lib/motion-account-sync';
import {
  createLiveLocalePreferenceService,
  startLocaleWithAccount,
} from './lib/locale-account-sync';
import { SessionProvider } from './contexts/SessionContext';
import { DraftProvider } from './contexts/DraftContext';
import { FocusProvider } from './contexts/FocusContext';
import { ToastProvider } from './contexts/ToastContext';
import { BreadcrumbProvider } from './contexts/BreadcrumbContext';
import { TokenUsageProvider } from './contexts/TokenUsageContext';
import './app.css';

export default function App() {
  let initialUrl: string | undefined;
  // The interface language (specs/Localization.md § WebUI): on the server each
  // request renders with its own localizer, from the locale cookie or
  // Accept-Language, never the process-wide default; in the browser the
  // reactive default, which setLocale changes without a reload (the saved
  // choice is applied once hydrated: lib/interface-language).
  let l10n: Accessor<Localizer> = defaultLocalizer;
  if (isServer) {
    const event = getRequestEvent();
    if (event) {
      initialUrl = event.request.url;
      const requestLocalizer = localizerForRequest(event.request.headers, appCatalogs);
      l10n = () => requestLocalizer;
    }
  }

  // Hydration marker for E2E tests: SSR ships interactive-looking HTML
  // for cards/buttons but their click handlers only attach once Solid
  // finishes client hydration. Playwright tests that race the click
  // against hydration (waiting only for selector visibility, which the
  // SSR HTML satisfies immediately) get silent click misses. This
  // marker lets tests wait until `document.body.dataset.hydrated`
  // flips to `"true"`, after which Solid's delegated handlers are in
  // place. See webui/e2e-tests/test-helpers/mock-server.ts
  // `gotoWithMockData` for the consumer.
  onMount(() => {
    if (typeof document !== 'undefined') {
      document.body.dataset['hydrated'] = 'true';
    }
    // Client attention reports (UI-Introspection-and-Steering-Broker.md § Client Attention Reports).
    void startAppAttentionReporter();
    // The saved interface language, once hydrated in the server's, and its
    // account sync (specs/Localization.md § WebUI).
    onCleanup(startLocaleWithAccount(createLiveLocalePreferenceService(apiClient)));
  });

  return (
    <MetaProvider>
      {/* The product name is never translated (l10n/glossary.toml). */}
      <Title>{format(verbatim('Agent Harbor'))}</Title>
      {/* Rendered outside the L10nProvider below, so it reads the request's
          localizer directly: the server renders it in the request's locale. */}
      <Meta
        name="description"
        content={l10n().format(t`Create and manage AI agent coding sessions`)}
      />
      <Meta
        name="viewport"
        content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content"
      />
      {/*
        Outermost application boundary. It wraps the providers too, not just the
        router: a provider that reads the API during setup can throw as readily
        as a route can, and an error that escapes here reaches SolidStart's own
        boundary, whose whole output is "Error | Uncaught Client Exception".
      */}
      <AppErrorBoundary>
        <L10nProvider localizer={l10n}>
          <PlatformProvider>
            {/* The theme is an account preference (Themes.md THM-8). */}
            <ThemeProvider
              preferences={() => createLiveThemePreferenceService(apiClient)}
              motionPreferences={() => createLiveMotionPreferenceServices(apiClient)}
            >
              <ToastProvider>
                <SessionProvider>
                  <DraftProvider>
                    <FocusProvider>
                      <BreadcrumbProvider>
                        <TokenUsageProvider>
                          <Router
                            {...(initialUrl ? { url: initialUrl } : {})}
                            root={props => <Suspense>{props.children}</Suspense>}
                          >
                            <FileRoutes />
                          </Router>
                        </TokenUsageProvider>
                      </BreadcrumbProvider>
                    </FocusProvider>
                  </DraftProvider>
                </SessionProvider>
              </ToastProvider>
            </ThemeProvider>
          </PlatformProvider>
        </L10nProvider>
      </AppErrorBoundary>
    </MetaProvider>
  );
}
