/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Self-contained standalone static site entry for Show HN / `docs.agent-harbor.com`
 * hosting (`ICSR-AREQ10`). Reads `?manifest=...`, `?ahrc=...`, `?bundle=...`,
 * and `?choreography=...` query parameters and mounts `<ah-canvas-replay>` with
 * bidirectional URL-hash state (`#t=&session=&layout=&zoom=&x=&y=`).
 */

import {
  mountCanvasReplay,
  parseStaticQueryParams,
  registerCanvasReplayElement,
  type CanvasReplayControllerApi,
} from './index';

declare global {
  interface Window {
    __AH_CANVAS_REPLAY__?: CanvasReplayControllerApi;
  }
}

registerCanvasReplayElement();

function bootStaticEmbed(): void {
  const container = document.getElementById('app');
  if (!container) return;

  const query = parseStaticQueryParams(window.location.search);
  const manifestUrl = query.manifestUrl ?? (!query.ahrcUrl ? './replay-manifest.json' : undefined);

  mountCanvasReplay(container, {
    ...(manifestUrl ? { manifestUrl } : {}),
    ...(query.ahrcUrl ? { ahrcUrl: query.ahrcUrl } : {}),
    ...(query.choreographyUrl ? { choreographyUrl: query.choreographyUrl } : {}),
    ...(query.layout ? { initialLayout: query.layout } : {}),
    ...(query.autoplay !== undefined ? { autoplay: query.autoplay } : {}),
    ...(query.loop !== undefined ? { loop: query.loop } : {}),
    ...(query.allowDownloadAhr !== undefined ? { allowDownloadAhr: query.allowDownloadAhr } : {}),
    preferCanvas2D: query.renderer === 'canvas2d',
    syncHash: true,
    onReady: api => {
      window.__AH_CANVAS_REPLAY__ = api;
    },
  });
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', bootStaticEmbed, { once: true });
} else {
  bootStaticEmbed();
}
