// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `@agent-harbor/plugin-host` — the experimental JavaScript Plugin Host and the
 * producer side of the versioned Plugin Protocol. Everything here is inert
 * unless `experimental.plugins` is enabled. See
 * `specs/Plugin-Framework.md`.
 */

export * from './protocol.js';
export * from './plugin-api.js';
export * from './panel-span.js';
export * from './plugin-options.js';
export * from './host.js';
export * from './morph.js';
export * from './client-runtime.js';
export * from './live-host.js';
export * from './capabilities.js';
export * from './extension-points.js';
export * from './inbox.js';
export * from './activity.js';
export * from './services.js';
export * from './scope.js';
export * from './live-services.js';
export * from './conformance.js';
export * from './marketplace.js';
