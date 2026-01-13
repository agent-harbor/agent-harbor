/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// LiveStore Web Worker
// This worker handles the persistent storage and syncing for LiveStore

// Polyfill for Vite dev mode - must be imported first
import '@livestore/adapter-web/worker-vite-dev-polyfill';

import { makeWorker } from '@livestore/adapter-web/worker';
import { schema } from './schema';

// Initialize the worker with our schema
makeWorker({ schema });
