/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * @agent-harbor/platform-contract — the always-present public API surface for
 * Agent Harbor platform (commercial) features.
 *
 * Architectural separation ("Feature Slots" pattern, see
 * platform/specs/Platform-Commercial.md → "Architectural Separation"):
 *
 *   - The open-source dashboard's thin route shells import the *contract*
 *     (this package), NEVER a bare `@agent-harbor/platform/...` import with a
 *     runtime `.catch()`. A `.catch()` only handles a runtime promise
 *     rejection; the bundler (Rollup/Vite) still resolves the bare specifier at
 *     build time when constructing the module graph, so a missing private
 *     submodule would break the build.
 *
 *   - This contract package is part of the OPEN repo and is therefore ALWAYS
 *     resolvable, whether or not the private `platform/` git submodule is
 *     checked out. The implementations exported from here are genuinely
 *     functional open-source stubs — they are the legitimate open fallback, not
 *     throwing placeholders.
 *
 *   - When the private submodule IS present, the WebUI bundler aliases this
 *     package (and its `./viewmodel/*` subpaths) to the commercial
 *     `@agent-harbor/platform` implementations via `resolve.alias` in
 *     `webui/app/app.config.ts`. When the submodule is ABSENT, the alias is not
 *     installed and imports fall through to the stubs in this package.
 *
 * Because both the alias target (commercial) and the fallback (these stubs)
 * expose the *same* exported surface, the open dashboard builds and runs
 * identically in both configurations — proven by the present/absent build
 * matrix (`just webui-build-matrix`).
 */

export * from './viewmodel/auth-vm';
export * from './viewmodel/team-vm';
export * from './viewmodel/billing-vm';
export * from './viewmodel/subscription-vm';
export * from './viewmodel/onboarding-vm';
export * from './viewmodel/executors-vm';
export * from './viewmodel/org-settings-vm';
export * from './viewmodel/usage-vm';
export * from './viewmodel/admin-customers-vm';
export * from './viewmodel/admin-revenue-vm';
export * from './viewmodel/device-verification-vm';
export * from './viewmodel/security-vm';
