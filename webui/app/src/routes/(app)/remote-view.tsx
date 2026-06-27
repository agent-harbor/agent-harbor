/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Remote View Page
 *
 * Shows a live, interactive view of a headless desktop session via an embedded
 * noVNC web client. This lets a user see and drive the headless desktop from
 * the WebUI — for example to complete an interactive login such as
 * chatgpt.com.
 *
 * The page polls `GET /api/v1/desktop/remote-view` on a short interval so it
 * automatically picks up a session as soon as one becomes active (and clears
 * the embed when it goes away), without requiring a manual page refresh.
 */

import { createResource, onCleanup } from 'solid-js';
import { Meta, Title } from '@solidjs/meta';

import { apiClient } from '~/lib/api';
import { RemoteViewPanel } from '~/components/remote-view/RemoteViewPanel';

/** Poll interval (ms) for refreshing remote-view status. */
const REMOTE_VIEW_POLL_INTERVAL_MS = 3000;

export default function RemoteView() {
  const [status, { refetch }] = createResource(() => apiClient.getRemoteViewStatus());

  // Poll so the page picks up a session becoming active (or going away) without
  // a manual refresh. Browser-only: the interval never starts during SSR.
  if (typeof window !== 'undefined') {
    const timer = window.setInterval(() => {
      void refetch();
    }, REMOTE_VIEW_POLL_INTERVAL_MS);
    onCleanup(() => window.clearInterval(timer));
  }

  return (
    <>
      <Title>Agent Harbor — Remote View</Title>
      <Meta
        name="description"
        content="See and drive a live remote view of a headless desktop session from the Agent Harbor WebUI."
      />
      <div class="flex h-full flex-col p-6">
        <div class="mb-4">
          <h1 class="text-lg font-bold text-heading">Remote View</h1>
          <p class="mt-1 text-sm text-secondary">
            See and drive a live headless desktop session — for example to log into a site such as
            chatgpt.com.
          </p>
        </div>
        <div class="min-h-0 flex-1">
          {/*
            Read `status.latest` rather than `status()`. The page polls on an
            interval via `refetch()`; reading the resource getter under the
            app-level `<Suspense>` boundary (see app.tsx) re-suspends on every
            refetch, which detaches and re-attaches this route's subtree —
            silently reloading the embedded noVNC <iframe> (and tearing down the
            live VNC connection) on each poll. `latest` returns the most recent
            resolved value without suspending on refetch, so the iframe mounts
            once and stays connected for the lifetime of the session.
          */}
          <RemoteViewPanel status={status.latest} loading={status.loading} />
        </div>
      </div>
    </>
  );
}
