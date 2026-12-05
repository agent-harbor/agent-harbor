/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// @refresh reload
import { createHandler, StartServer } from '@solidjs/start/server';

import { motionBootScript, themeBootScript } from '@agent-harbor/webui-shared/lib/ui-settings';

// The saved theme (`ui.theme`) and motion (`ui.motion`, `ui.motionSpeed`) on
// the root before the first paint: a classic script in the head runs before
// the body is drawn, so the page never shows the default theme first
// (specs/Design-System/Themes.md) and nothing animates against the user's
// motion choice (Design-System.md, "Motion").
const BOOT = themeBootScript() + motionBootScript();

export default createHandler(() => (
  <StartServer
    document={({ assets, children, scripts }) => (
      <html lang="en">
        <head>
          <meta charset="utf-8" />
          <meta
            name="viewport"
            content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content"
          />
          <title>Agent Harbor</title>
          <link rel="icon" href="/favicon.ico" />
          <script innerHTML={BOOT} />
          {assets}
        </head>
        <body>
          <div id="app">{children}</div>
          {scripts}
        </body>
      </html>
    )}
  />
));
