/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Router, Route } from '@solidjs/router';
import { MetaProvider, Title, Meta } from '@solidjs/meta';
import { Suspense } from 'solid-js';

import { SessionProvider } from './contexts/SessionContext';
import { DraftProvider } from './contexts/DraftContext';
import { FocusProvider } from './contexts/FocusContext';
import { ToastProvider } from './contexts/ToastContext';
import { BreadcrumbProvider } from './contexts/BreadcrumbContext';
import { LiveStoreProvider } from './livestore/LiveStoreProvider';
import AppLayout from './routes/(app)';
import Dashboard from './routes/(app)/dashboard';
import TaskDetailsPage from './routes/(app)/tasks/[id]';
import SettingsPage from './routes/(app)/settings';
import './app.css';

// Loading component for Suspense boundaries
function LoadingSpinner() {
  return (
    <div class="flex h-screen items-center justify-center bg-white">
      <div class="flex flex-col items-center gap-4">
        <div class="h-8 w-8 animate-spin rounded-full border-4 border-gray-200 border-t-blue-600"></div>
        <p class="text-sm text-gray-500">Loading...</p>
      </div>
    </div>
  );
}

// LiveStore loading state component
function LiveStoreLoading() {
  return (
    <div class="flex h-screen items-center justify-center bg-white">
      <div class="flex flex-col items-center gap-4">
        <div class="h-8 w-8 animate-spin rounded-full border-4 border-gray-200 border-t-indigo-600"></div>
        <p class="text-sm text-gray-500">Initializing store...</p>
      </div>
    </div>
  );
}

export default function App() {
  return (
    <MetaProvider>
      <Title>Agent Harbor</Title>
      <Meta name="description" content="Create and manage AI agent coding sessions" />
      <Meta name="viewport" content="width=device-width, initial-scale=1.0" />
      <ToastProvider>
        <LiveStoreProvider fallback={<LiveStoreLoading />}>
          <SessionProvider>
            <DraftProvider>
              <FocusProvider>
                <BreadcrumbProvider>
                  <Router
                    root={props => (
                      <Suspense fallback={<LoadingSpinner />}>{props.children}</Suspense>
                    )}
                  >
                    <Route path="/" component={AppLayout}>
                      <Route path="/" component={Dashboard} />
                      <Route path="/tasks/:id" component={TaskDetailsPage} />
                      <Route path="/settings" component={SettingsPage} />
                    </Route>
                  </Router>
                </BreadcrumbProvider>
              </FocusProvider>
            </DraftProvider>
          </SessionProvider>
        </LiveStoreProvider>
      </ToastProvider>
    </MetaProvider>
  );
}
